//! 先只读评估整个请求。需要用户决定时结束后台任务，继续生成时重新取得写锁并复核来源。
use super::*;
use super::generation::{Execution, check_page_scope, service_url};
use super::jobs::{WikiJob, emit_agent_progress, retry_rate_limit};
use khaslana::ai::{AiApiType, AiProviderSettings};
use khaslana::ui_i18n::{UiMessage, encode};
use khaslana::wiki::agent::{WikiExploration, WikiGenerationOptions, WikiGenerationStats, assess_chapter};
use khaslana::wiki::catalog::{PageSpec, WikiCatalog};
use khaslana::wiki::diagnostics::{self, Activity, Status};
use khaslana::wiki::planning::{PlanConfig, SplitEvidence, SplitProposal, split_capacity};
use khaslana::wiki::preferences::{WikiAiPreferences, WikiSplitMode};
use std::collections::BTreeSet;

mod decision;

pub(super) const EXPIRED: UiMessage = UiMessage::new("wiki.split.review.expired", "章节、提交或生成设置已变化，请重新生成。", "The chapter, commit or generation settings changed. Start generation again.");
pub(super) const ASSESSING: UiMessage = UiMessage::new("wiki.split.review.assessing", "评估章节拆分 {current}/{total} · {title}", "Checking for splits {current}/{total} · {title}");

// 等待确认期间不保留客户端、凭据、仓库连接或写锁。服务地址的变化还会主动清理建议。
#[derive(Clone, PartialEq)]
struct Model {
    api: AiApiType,
    endpoint: Option<url::Url>,
    name: String,
    max_tokens: u32,
    temperature: f32,
    effort: Option<String>,
}

impl From<&AiProviderSettings> for Model {
    fn from(settings: &AiProviderSettings) -> Self {
        Self { api: settings.api_type, endpoint: service_url(settings), name: settings.model.clone(),
            max_tokens: settings.max_tokens, temperature: settings.temperature, effort: settings.reasoning_effort.clone() }
    }
}

#[derive(Clone)]
pub(super) struct PreparedPage {
    exploration: WikiExploration,
    usage: Arc<Mutex<WikiGenerationStats>>,
    failure: Option<String>,
}

impl PreparedPage {
    pub(super) fn resume(self, options: &mut WikiGenerationOptions) -> Option<String> {
        // 只移交配对的工具历史和计量，权限与取消标记由新任务提供。
        options.usage = self.usage;
        options.exploration = self.exploration;
        self.failure
    }
}

#[derive(Clone)]
pub(crate) struct SplitReview {
    pub(super) id: u64,
    pub(super) batch: bool,
    pub(super) proposals: Vec<SplitProposal>,
    pub(super) selected: BTreeSet<String>,
    pub(super) generate_children: bool,
    pub(super) targets: Vec<(String, bool)>,
    pub(super) prepared: HashMap<String, PreparedPage>,
    tab: RepoTabId,
    key: String,
    revision: WikiRevision,
    generation: String,
    pub(super) config: PlanConfig,
    languages: TaskLanguages,
    model: Model,
    prefs: WikiAiPreferences,
    changed: HashSet<String>,
}

impl std::fmt::Debug for SplitReview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SplitReview").field("id", &self.id).field("count", &self.proposals.len()).finish()
    }
}

impl RepositoryView {
    pub(super) fn start_wiki_pages(&mut self, targets: Vec<(String, bool)>, batch: bool) {
        let (Some(tab), Some(key), Some(revision), Some(snapshot)) = (self.active_tab_id(), self.active_wiki_repo_key(),
            self.wiki.revision.clone(), self.wiki.snapshot.as_ref()) else { return };
        if targets.is_empty() || self.wiki.split_review.is_some() { return; }
        let prefs = self.wiki_ai_preferences.clone();
        let changed = targets.iter().filter_map(|(slug, _)| {
            matches!(self.wiki.staleness.get(slug), Some(PageStaleness::Direct { .. } | PageStaleness::BaseUnavailable { .. }))
                .then(|| slug.clone())
        }).collect();
        let review = SplitReview {
            id: 0, batch, targets, tab, key, revision, generation: snapshot.generation.clone(),
            config: self.wiki.plan_config.clone(), languages: self.review_languages(), model: Model::from(&self.ai_settings),
            generate_children: prefs.split.generate_children, prefs, changed, selected: BTreeSet::new(),
            proposals: Vec::new(), prepared: HashMap::new(),
        };
        self.start_wiki_job(WikiJob::Pages(Box::new(review)));
    }

    fn review_languages(&self) -> TaskLanguages {
        TaskLanguages { system: self.language_preferences.prompt.resolve(self.ui_language),
            output: self.locked_wiki_language().unwrap_or(self.ui_language) }
    }

    pub(super) fn review_is_current(&self, review: &SplitReview) -> bool {
        self.active_tab_id() == Some(review.tab) && self.active_wiki_repo_key().as_ref() == Some(&review.key)
            && self.wiki.ready_to_write() && self.wiki.branch_mismatch.is_none()
            && self.wiki.revision.as_ref() == Some(&review.revision) && self.wiki.head_commit_oid == review.revision.head.oid
            && self.wiki.snapshot.as_ref().is_some_and(|s| s.generation == review.generation)
            && self.wiki.plan_config == review.config && self.wiki_ai_preferences == review.prefs
            && self.ai_settings.is_usable() && Model::from(&self.ai_settings) == review.model
            && self.review_languages() == review.languages
    }

    pub(super) fn receive_split_review(&mut self, review: Box<SplitReview>) {
        if !self.active_wiki_jobs.get(&review.key).is_some_and(|j| j.job_id == review.id && j.kind == WikiJobKind::Pages) { return; }
        let Some(active) = self.active_wiki_jobs.remove(&review.key) else { return };
        if active.cancel_flag.load(Ordering::Acquire) { return; }
        self.with_tab_context(review.tab, |this| {
            if this.active_wiki_repo_key().as_ref() != Some(&review.key) { return; }
            if !this.review_is_current(&review) || this.wiki.plan_preview.is_some() || this.wiki.knowledge.open {
                this.wiki.error = Some(encode(EXPIRED, &[]));
                return;
            }
            this.open_plan_settings();
            this.wiki.error = None;
            this.wiki.split_review = Some(review);
        });
    }

    pub(super) fn resolve_split_review(&mut self, id: u64, keep_all: bool) {
        let Some(review) = self.wiki.split_review.as_ref() else { return };
        if review.id != id || !self.wiki.knowledge.open || self.active_wiki_job().is_some() { return; }
        if !self.review_is_current(review) {
            self.wiki.knowledge.error = Some(encode(EXPIRED, &[]));
            return;
        }
        let Some(mut review) = self.wiki.split_review.take() else { return };
        if keep_all { review.selected.clear(); }
        self.dismiss_wiki_plan();
        self.start_wiki_job(WikiJob::Pages(review));
    }
}

impl SplitReview {
    /// 新请求的 id 尚未分配。恢复请求持有最初评估的 id，绝不再次进入评估。
    pub(super) fn needs_assessment(&self) -> bool {
        self.id == 0 && self.prefs.split.effective_mode(self.batch) != WikiSplitMode::Single
            && self.targets.iter().any(|(slug, _)| slug != "overview")
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn assess(&mut self, job: u64, execution: &Execution, path: &Path, data: &Path,
        storage: &khaslana::AppStorage, service: &khaslana::GitService, client: &ChatClient,
        cancelled: &AtomicBool, tx: &async_channel::Sender<UiEvent>) -> khaslana::Result<bool> {
        self.id = job;
        let store = WikiStore::open_if_exists(data, path)?.ok_or_else(workspace_changed)?;
        self.revision.verify(path, Some(&store))?;
        let head = &self.revision.head;
        let state = store.load_state()?.ok_or_else(workspace_changed)?;
        if !state.branch_name.is_empty() && state.branch_name != head.branch { return Err(workspace_changed()); }
        let catalog = store.load_catalog()?;
        let repo = khaslana::GitService::open_repository(path)?;
        let tree = repo.find_commit(git2::Oid::from_str_ext(&head.oid, repo.object_format())?)?.tree()?;
        let mut reserved = 0;
        let mut consecutive_failures = 0;
        let total = self.targets.len();
        for (idx, (slug, incremental)) in self.targets.iter().enumerate() {
            if cancelled.load(Ordering::Acquire) { return Err(workspace_changed()); }
            let Some(spec) = catalog.specs.get(slug) else { continue };
            check_page_scope(execution.roots(), Some(spec))?;
            let options = execution.options(&spec.roots, &spec.template);
            let capacity = split_capacity(slug, &catalog, &self.config, &options.policy, self.prefs.split.recursive)?
                .saturating_sub(reserved);
            if capacity < 2 { continue; }
            let decision = decision::lookup(storage, &self.key, &catalog, slug, spec, &options.policy, &tree)?;
            if decision == Some(true) { continue; }
            if *incremental && decision.is_none() && !self.changed.contains(slug)
                && !catalog.changed_specs.contains(slug) && !catalog.review_required.contains(slug) { continue; }
            let verify = || {
                execution.verify(path, head)?;
                if Some(store.data_version()?) != self.revision.data_version { return Err(workspace_changed()); }
                Ok(())
            };
            verify()?;
            let start = Instant::now();
            let mut evidence = SplitEvidence::default();
            let result = retry_rate_limit(cancelled, || {
                verify()?;
                assess_chapter(&options, path, &head.oid, Some(&execution.snapshot.db_path), Some(data), spec,
                    capacity, service, client, self.languages, cancelled, |event| match event {
                        WikiAgentEvent::RequestStarted => send_ui_event(tx, UiEvent::WikiJobProgress {
                            repo_key: self.key.clone(), job_id: job, current_target: slug.clone(), done: idx, total,
                            phase_message: encode(ASSESSING, &[("title", &spec.title), ("current", &(idx + 1).to_string()),
                                ("total", &total.to_string())]), delta_content: None,
                            reset_preview: true, plan_step: None, stream_chars: None,
                        }),
                        WikiAgentEvent::Delta { .. } => {},
                        other => emit_agent_progress(tx, &self.key, job, slug, idx, total, other),
                    }, |name, content| evidence.observe(&tree, &options.policy, name, content), verify)
            });
            diagnostics::record(data, job, Activity::Assessment, start.elapsed(),
                Status::from_result(&result, cancelled.load(Ordering::Acquire)), Some(&options.stats()));
            verify()?;
            let failure = match result {
                Ok(None) => return Err(workspace_changed()),
                Ok(Some(raw)) => {
                    consecutive_failures = 0;
                    if let Some(proposal) = evidence.proposal(&raw, slug, &catalog, &self.config, &options.policy)?
                        && proposal.children().len() <= capacity {
                        reserved += proposal.children().len();
                        self.selected.insert(slug.clone());
                        self.proposals.push(proposal);
                    }
                    None
                }
                Err(error) => {
                    // 中间有直接写正文的页面时，不能让评估阶段跳过它并提前截断后面的评估。
                    if idx > 0 && !self.prepared.contains_key(&self.targets[idx - 1].0) { consecutive_failures = 0; }
                    consecutive_failures += 1;
                    Some(wiki_error_text(error))
                }
            };
            self.prepared.insert(slug.clone(), PreparedPage {
                exploration: options.exploration, usage: options.usage, failure,
            });
            if consecutive_failures >= self.prefs.consecutive_failures { break; }
        }
        self.revision.verify(path, Some(&store))?;
        execution.verify(path, head)?;
        Ok(!self.proposals.is_empty() && self.prefs.split.effective_mode(self.batch) == WikiSplitMode::Confirm)
    }

    /// 只在写锁内处理已选建议。取消或关闭面板从不写入拒绝记录。
    pub(super) fn apply(&mut self, execution: &Execution, path: &Path, store: &mut WikiStore,
        storage: &khaslana::AppStorage) -> khaslana::Result<()> {
        let head = &self.revision.head;
        self.revision.verify(path, Some(store))?;
        execution.verify(path, head)?;
        store.expect_index_generation(&execution.snapshot.db_path, &self.generation)?;
        let catalog = store.load_catalog()?;
        let repo = khaslana::GitService::open_repository(path)?;
        let tree = repo.find_commit(git2::Oid::from_str_ext(&head.oid, repo.object_format())?)?.tree()?;
        let mut accepted = Vec::new();
        for proposal in self.proposals.drain(..) {
            let slug = proposal.slug();
            let spec = catalog.specs.get(slug).ok_or_else(workspace_changed)?;
            check_page_scope(execution.roots(), Some(spec))?;
            if self.selected.contains(slug) {
                accepted.push(proposal);
            } else {
                decision::remember(storage, &self.key, &catalog, spec, &proposal, &tree)?;
            }
        }
        if !accepted.is_empty() {
            execution.verify(path, head)?;
            let added = store.apply_split_proposals(path, head, &self.config, &accepted)?;
            for (slug, incremental) in &mut self.targets {
                if self.selected.contains(slug) { *incremental = false; }
            }
            // 只追加本轮新建的直接子页。下一次主动生成才考虑更深的拆分。
            if self.generate_children { self.targets.extend(added.into_iter().map(|slug| (slug, false))); }
        }
        Ok(())
    }
}

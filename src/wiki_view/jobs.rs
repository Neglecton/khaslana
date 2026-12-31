//! 生成任务持有入队时的仓库基准，取消与异常都按 job_id 收尾。
use super::*;

use super::generation::{Execution, PlanSource, PublishedWiki, check_page_scope};
use khaslana::wiki::planning::{PlanConfig, PlanPreview};
use khaslana::wiki::diagnostics::{self, Activity, Status};
use khaslana::ui_i18n::{UiMessage, encode};

pub(super) enum WikiJob {
    Plan(PlanConfig),
    Split(PlanConfig, String),
    Apply(Box<PlanPreview>, PlanSource, bool),
    Pages(Box<review::SplitReview>),
    Symbol(Box<SymbolLensModel>),
    File(String),
}

const NO_TARGETS: UiMessage = UiMessage::new("wiki.batch.none", "当前目录没有符合条件的页面。", "No matching pages in this section.");

const MAX_PREVIEW_BYTES: usize = 24 * 1024;
const MAX_RECENT_QUERIES: usize = 3;

impl ActiveWikiJob {
    pub(super) fn new(job_id: u64, kind: WikiJobKind, target: &str, total: usize, head_oid: String) -> Self {
        Self {
            job_id, kind, head_oid, current_target: target.to_owned(), done: 0, total,
            phase_message: String::new(), assessment_title: None, plan_phase: String::new(), plan_step: 0,
            last_query: String::new(), recent_queries: Vec::new(), phase_started: Instant::now(),
            activity: WikiActivity::Working, last_tick_seconds: None,
            streaming_preview: String::new(), preview_generation: 0, received_chars: 0,
            thinking_chars: 0, preview_clipped: false,
            cancel_flag: Arc::default(), started: Arc::default(),
        }
    }

    pub(super) fn is_maintenance(&self) -> bool {
        matches!(self.kind, WikiJobKind::Maintenance(_))
    }

    pub(super) fn cancel(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        self.reset_preview();
        self.last_query.clear();
        self.recent_queries.clear();
        self.phase_message.clear();
        self.plan_phase.clear();
    }

    fn reset_preview(&mut self) {
        self.streaming_preview.clear();
        // 同一任务重试时，首批正文可能和上轮等长，不能仅按字符数复用预览。
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.received_chars = 0;
        self.thinking_chars = 0;
        self.preview_clipped = false;
        self.phase_started = Instant::now();
        self.activity = WikiActivity::Working;
        self.last_tick_seconds = None;
    }

    pub(super) fn begin_writing(&mut self, total: usize) {
        self.done = 0;
        self.total = total;
        self.assessment_title = None;
        self.last_query.clear();
        self.recent_queries.clear();
        self.phase_message.clear();
        self.reset_preview();
    }

    pub(super) fn begin_overview(&mut self) {
        self.kind = WikiJobKind::Pages;
        self.current_target = "overview".into();
        self.reset_preview();
    }

    pub(super) fn matches_body(&self, kind: WikiJobKind, target: &str, oid: &str) -> bool {
        self.kind == kind && self.current_target == target && self.head_oid == oid
            && !self.cancel_flag.load(Ordering::Acquire) && self.done < self.total
    }

    /// 只有切换目标或开始新请求才清空正文。术语表、工具和统计消息独立更新。
    #[cfg(test)]
    pub(crate) fn update_progress(&mut self, id: u64, target: String, done: usize, total: usize,
        phase: String, delta: Option<String>, reset: bool) {
        self.update_progress_ex(id, target, done, total, phase, delta, reset, None, None);
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_progress_ex(
        &mut self,
        id: u64,
        target: String,
        done: usize,
        total: usize,
        phase: String,
        delta: Option<String>,
        reset: bool,
        plan_step: Option<u8>,
        stream_chars: Option<(usize, usize)>,
    ) {
        if self.job_id != id || self.cancel_flag.load(Ordering::Acquire) {
            return;
        }
        // 仅阶段事件更新规划状态。校验失败后可能回到组织目录，工具和用量消息不推进阶段。
        if self.kind == WikiJobKind::Plan {
            if let Some(step) = plan_step {
                self.plan_step = step;
                self.total = total;
                self.done = done.min(total);
                self.plan_phase = phase;
                self.activity = WikiActivity::Working;
                self.phase_started = Instant::now();
                self.last_tick_seconds = None;
                return;
            }
        } else {
            if done < self.done || total != self.total {
                return;
            }
            if self.current_target != target || done != self.done {
                if !reset { return; }
                self.current_target = target;
                self.done = done;
                self.last_query.clear();
                self.recent_queries.clear();
            }
        }
        if reset {
            self.reset_preview();
            self.phase_message.clear();
            if self.kind == WikiJobKind::File { self.kind = WikiJobKind::Pages; }
            if phase.is_empty() { self.activity = WikiActivity::Waiting; }
        }
        if !phase.is_empty() {
            let key = khaslana::ui_i18n::message_key(&phase);
            if self.kind == WikiJobKind::Pages && reset && key.as_deref() == Some(review::ASSESSING.key) {
                // 请求与用量会连续刷新 phase_message，保留评估阶段直到正式队列开始。
                self.assessment_title = Some(phase);
            } else if key.as_deref() == Some(messages::TOOL_QUERY.key) {
                self.last_query = phase.clone();
                if self.recent_queries.last() != Some(&phase) {
                    if self.recent_queries.len() >= MAX_RECENT_QUERIES {
                        self.recent_queries.remove(0);
                    }
                    self.recent_queries.push(phase);
                }
                self.activity = WikiActivity::Working;
            } else {
                if matches!(self.activity, WikiActivity::Receiving | WikiActivity::Thinking) {
                    self.activity = WikiActivity::Working;
                    self.phase_started = Instant::now();
                }
                self.phase_message = phase;
            }
        }
        if let Some((content_chars, reasoning_chars)) = stream_chars {
            if reasoning_chars > 0 {
                self.thinking_chars = self.thinking_chars.saturating_add(reasoning_chars);
                if self.activity != WikiActivity::Receiving {
                    self.activity = WikiActivity::Thinking;
                }
            }
            if content_chars > 0 {
                self.received_chars = self.received_chars.saturating_add(content_chars);
                self.activity = WikiActivity::Receiving;
            }
        }
        if let Some(delta) = delta.filter(|s| !s.is_empty()) {
            self.received_chars += delta.chars().count();
            self.streaming_preview.push_str(&delta);
            // 只保留末段，避免大文档停在最早的 24 KiB。截取不能拆开 UTF-8 字符。
            if self.streaming_preview.len() > MAX_PREVIEW_BYTES {
                let start = self.streaming_preview.ceil_char_boundary(self.streaming_preview.len() - MAX_PREVIEW_BYTES);
                self.streaming_preview.drain(..start);
                self.preview_clipped = true;
            }
            if !self.streaming_preview.trim().is_empty() { self.activity = WikiActivity::Receiving; }
        }
        self.last_tick_seconds = None;
    }

    pub(crate) fn finish_target(&mut self, id: u64, kind: WikiJobKind, target: &str) -> bool {
        if self.job_id != id || self.kind != kind || self.current_target != target
            || self.cancel_flag.load(Ordering::Acquire) || self.done >= self.total { return false; }
        self.done += 1;
        self.current_target.clear();
        self.last_query.clear();
        self.recent_queries.clear();
        self.phase_message.clear();
        self.reset_preview();
        true
    }

    pub(super) fn take_progress_tick(&mut self, now: Instant) -> bool {
        let seconds = now.saturating_duration_since(self.phase_started).as_secs();
        self.last_tick_seconds.replace(seconds) != Some(seconds)
    }
}

impl WikiTabState {
    pub(super) fn batch_targets(&self, stale_only: bool, parent: Option<&str>) -> Vec<(String, bool)> {
        let Ok(nodes) = self.catalog.depth_first() else { return Vec::new() };
        let start = match parent {
            Some(id) => match nodes.iter().position(|(_, node)| node.id == id) {
                Some(index) => index,
                None => return Vec::new(),
            },
            None => 0,
        };
        let pages: HashMap<_, _> = self.pages.iter().map(|page| (page.slug.as_str(), page)).collect();
        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        for (offset, (depth, node)) in nodes.iter().skip(start).enumerate() {
            if parent.is_some() && offset > 0 && *depth <= nodes[start].0 { break; }
            let Some(slug) = &node.slug else { continue };
            let Some(page) = pages.get(slug.as_str()) else { continue };
            if !seen.insert(self.catalog.page_ids.get(slug).unwrap_or(slug)) { continue; }
            if stale_only {
                let Some(stale) = self.staleness.get(slug).filter(|s| s.is_actionable_stale()) else { continue };
                targets.push((slug.clone(), !matches!(stale, PageStaleness::BaseUnavailable { .. })));
            } else if matches!(page.status, WikiPageStatus::Pending | WikiPageStatus::Failed) {
                targets.push((slug.clone(), false));
            }
        }
        targets
    }
}

impl RepositoryView {
    pub(super) fn wiki_explain_file(&mut self, path: &str) {
        if self.wiki.project.data.files.get(path).is_none_or(|file| file.submodule) {
            return;
        }
        if let Some((slug, _)) = self.wiki.catalog.specs.iter().find(|(_, spec)| {
            spec.template == "file" && spec.roots.len() == 1 && spec.roots[0] == path
        }) {
            self.wiki_open_module_page(slug.clone(), true);
        } else {
            self.start_wiki_job(WikiJob::File(path.to_owned()));
        }
    }

    pub(super) fn wiki_start_single_page(&mut self, slug: String, incremental: bool) {
        self.start_wiki_pages(vec![(slug, incremental)], false);
    }

    /// 确认框绑定这次的页面集合和仓库版本。等待确认期间不重新按标签或筛选结果取页。
    pub(super) fn confirm_wiki_batch(&mut self, stale_only: bool, parent: Option<&str>) {
        let Some(tab) = self.active_tab_id() else { return };
        let Some(revision) = self.wiki.revision.clone() else { return };
        if !self.wiki.ready_to_write() || self.wiki.branch_mismatch.is_some() || self.active_wiki_job().is_some() { return; }
        let targets = self.wiki.batch_targets(stale_only, parent);
        if targets.is_empty() {
            self.status = encode(NO_TARGETS, &[]);
            return;
        }
        self.active_dialog = Some(DialogState::ConfirmWikiBatchGenerate { tab, revision, targets });
    }

    pub(super) fn wiki_start_batch_queue(&mut self, tab: RepoTabId, revision: &WikiRevision, targets: &[(String, bool)]) {
        if self.active_tab_id() != Some(tab) || self.wiki.revision.as_ref() != Some(revision) || targets.is_empty() { return; }
        self.start_wiki_pages(targets.to_vec(), true);
    }

    pub(crate) fn wiki_request_symbol_ai_dive(&mut self, lens: SymbolLensModel) {
        self.start_wiki_job(WikiJob::Symbol(Box::new(lens)));
    }

    pub(super) fn start_wiki_job(&mut self, job: WikiJob) {
        if self.is_remote_workspace() { return; }
        let Some(snapshot) = self.wiki.snapshot.clone() else { return };
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(revision) = self.wiki.revision.clone() else {
            return;
        };
        let replan = matches!(job, WikiJob::Plan(_))
            || matches!(&job, WikiJob::Apply(preview, ..) if preview.split_slug.is_none());
        let language = self.locked_wiki_language();
        let Some((repo_path, repo_key, data_dir, client, model, languages)) =
            self.prepare_wiki_ai_context(language, replan)
        else {
            return;
        };
        let Some(roots) = self.wiki_job_roots(&job) else { return };
        let (kind, target, total) = match &job {
            WikiJob::Plan(_) | WikiJob::Split(..) => (WikiJobKind::Plan, "", 1),
            WikiJob::Apply(..) => (WikiJobKind::Apply, "", 1),
            WikiJob::Pages(review) => (WikiJobKind::Pages, review.targets[0].0.as_str(), review.targets.len()),
            WikiJob::Symbol(lens) => (WikiJobKind::Symbol, lens.qualified_name.as_str(), 1),
            WikiJob::File(path) => (WikiJobKind::File, path.as_str(), 1),
        };
        let service = self.service_for_tab(tab_id);
        let (job_id, cancel_flag, started) = self.register_wiki_job(&repo_key, kind, target, total);
        let execution = self.wiki_execution(roots, cancel_flag.clone(), snapshot);
        let storage = self.storage.clone();
        let mut job = job;
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Wiki, move || {
            started.store(true, Ordering::Release);
            let start = Instant::now();
            let activity = match &job {
                WikiJob::Plan(_) | WikiJob::Split(..) => Activity::Plan,
                WikiJob::Apply(..) => Activity::Apply,
                WikiJob::Pages(_) => Activity::Batch,
                WikiJob::File(_) => Activity::File,
                WikiJob::Symbol(_) => Activity::Symbol,
            };
            let outcome = catch_unwind(AssertUnwindSafe(|| -> khaslana::Result<JobResult> {
                execution.verify(&repo_path, &revision.head)?;
                if let WikiJob::Plan(config) | WikiJob::Split(config, _) = &job {
                    // 预览只读。网络期间不持有写锁，返回和应用时分别复核所有版本。
                    let store = WikiStore::open_if_exists(&data_dir, &repo_path)?;
                    revision.verify(&repo_path, store.as_ref())?;
                    let split = if let WikiJob::Split(_, slug) = &job { Some(slug.as_str()) } else { None };
                    return execution.preview(&repo_path, &data_dir, repo_key.clone(), tab_id, job_id, revision, config.clone(), split,
                        store.as_ref(), languages, model, &client, &tx).map(JobResult::Preview);
                }
                if let WikiJob::Pages(review) = &mut job && review.needs_assessment()
                    && review.assess(job_id, &execution, &repo_path, &data_dir, &storage, &service, &client, &cancel_flag, &tx)?
                {
                    let WikiJob::Pages(review) = job else { unreachable!() };
                    return Ok(JobResult::Preview(Some(WikiGenerationEvent::Review(review))));
                }
                execution.verify(&repo_path, &revision.head)?;
                let _lock = khaslana::wiki::store::acquire_wiki_write_lock(&data_dir, &repo_path)?;
                let store = WikiStore::open_if_exists(&data_dir, &repo_path)?;
                revision.verify(&repo_path, store.as_ref())?;
                if !replan
                    && let Some(store) = &store
                    && let Some(state) = store.load_state()?
                    && !state.branch_name.is_empty()
                    && state.branch_name != revision.head.branch
                {
                    return Err(workspace_changed());
                }
                let mut prepared = HashMap::new();
                let targets = match job {
                    WikiJob::Plan(_) | WikiJob::Split(..) => unreachable!(),
                    WikiJob::Apply(preview, source, overview) => {
                        let generate = overview && preview.new_pages.iter().any(|p| p.kind == WikiPageKind::Overview);
                        let published = execution.publish(&repo_path, &data_dir, &source, &preview)?;
                        send_ui_event(&tx, UiEvent::WikiGeneration(Box::new(WikiGenerationEvent::Applied {
                            key: repo_key.clone(), tab: tab_id, job: job_id, overview: generate, published: Box::new(published),
                        })));
                        if !generate { return Ok(JobResult::Done(None)); }
                        vec![("overview".to_owned(), false)]
                    }
                    WikiJob::Symbol(lens) => {
                        run_symbol_note_job(&execution, &repo_path, &repo_key, &data_dir, job_id,
                            &revision.head, *lens, &service, &client, &model, languages, &cancel_flag, &tx)?;
                        return Ok(JobResult::Done(None));
                    }
                    WikiJob::File(path) => {
                        let options = execution.options(&[], "file");
                        if !options.policy.allows(&path) { return Err(workspace_changed()); }
                        execution.verify(&repo_path, &revision.head)?;
                        let mut store = WikiStore::open(&data_dir, &repo_path)?;
                        store.expect_index_generation(&execution.snapshot.db_path, &execution.snapshot.generation)?;
                        ensure_symbol_wiki(&store, &repo_path, &revision.head, languages.output, &model)?;
                        let slug = store.prepare_file_page(&path, languages.output.kit_locale())?;
                        vec![(slug, false)]
                    }
                    WikiJob::Pages(mut review) => {
                        if review.id != 0 {
                            let mut store = store.ok_or_else(workspace_changed)?;
                            let split = review.selected.first().cloned();
                            if !review.proposals.is_empty() {
                                review.apply(&execution, &repo_path, &mut store, &storage)?;
                            }
                            let published = split.map(|slug| PublishedWiki::read(&store, &revision.head,
                                &review.config, Some(slug)).map(Box::new)).transpose()?;
                            send_ui_event(&tx, UiEvent::WikiGeneration(Box::new(WikiGenerationEvent::Writing {
                                tab: tab_id, key: repo_key.clone(), job: job_id, total: review.targets.len(), published,
                            })));
                        }
                        prepared = review.prepared;
                        review.targets
                    }
                };
                run_batch_pages_job(&execution, &repo_path, &repo_key, &data_dir, job_id, &revision.head,
                    targets, prepared, &service, &client, &model, languages, &cancel_flag, &tx).map(JobResult::Done)
            }));
            // 各页独立记录生成结果。外层只补充预检、发布或异常中断的信息。
            let failure = match &outcome {
                Err(_) => Some(Status::Panic),
                Ok(Err(_)) if cancel_flag.load(Ordering::Acquire) => Some(Status::Cancelled),
                Ok(Err(err)) => Some(Status::Failed(err.message_key())),
                _ => None,
            };
            if let Some(status) = failure {
                diagnostics::record(&data_dir, job_id, activity, start.elapsed(), status, None);
            }
            let (summary, error) = match outcome {
                Ok(Ok(JobResult::Preview(Some(event)))) if !cancel_flag.load(Ordering::Acquire) => {
                    send_ui_event(&tx, UiEvent::WikiGeneration(Box::new(event)));
                    return;
                }
                Ok(Ok(JobResult::Done(summary))) if !cancel_flag.load(Ordering::Acquire) => (summary, None),
                Ok(Ok(_)) => (None, None),
                Ok(Err(err))
                    if err.is_message(khaslana::types::domain_ui_resources::WIKI_CANCELLED.key) =>
                {
                    (None, None)
                }
                Ok(Err(err)) => (None, Some(wiki_error_text(err))),
                Err(payload) => (None, Some(crate::tasks::panic_message(payload))),
            };
            send_ui_event(
                &tx,
                UiEvent::WikiJobCompleted {
                    repo_key,
                    job_id,
                    summary,
                    error,
                    cleared: None,
                },
            );
        });
    }

    /// 维护动作与生成共享仓库互斥，避免旧页签关闭后新页签重复写入。
    pub(super) fn start_wiki_maintenance(&mut self, clear: bool) {
        let Some(repo_key) = self.active_wiki_repo_key() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        let Some(data_dir) = khaslana::storage::active_data_dir() else {
            return;
        };
        let Some(revision) = self.wiki.revision.clone() else {
            return;
        };
        if self.active_wiki_job().is_some() || self.wiki.loading {
            return;
        }
        let phase = if clear {
            messages::CLEAR_WIKI
        } else {
            messages::SYNC_TO_CURRENT_BRANCH
        };
        let (job_id, _, _) = self.register_wiki_job(&repo_key, WikiJobKind::Maintenance(phase), "", 1);
        let tx = self.tx.clone();
        let storage = self.storage.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let result = wiki_task_result(|| {
                if clear {
                    storage.set_meta_value(&khaslana::wiki::project_tree::preferences_key(&repo_path), "")?;
                    let head = WikiHead::read(&repo_path).ok();
                    clear_repo_wiki_data(
                        &data_dir,
                        &repo_path,
                        head.as_ref().map(|h| h.oid.as_str()),
                    )
                    .map(Some)
                } else {
                    khaslana::wiki::workspace::sync_branch(&data_dir, &repo_path, &revision)?;
                    Ok(None)
                }
            });
            let (cleared, error) = match result {
                Ok(pruned) => (pruned, None),
                Err(err) => (None, Some(err)),
            };
            send_ui_event(
                &tx,
                UiEvent::WikiJobCompleted {
                    repo_key,
                    job_id,
                    summary: None,
                    error,
                    cleared,
                },
            );
        });
    }

    pub(crate) fn wiki_cancel_active_job(&mut self) {
        let Some(key) = self.active_wiki_repo_key() else {
            return;
        };
        let mut remove_immediately = false;
        if let Some(job) = self.active_wiki_jobs.get_mut(&key) {
            if job.is_maintenance() { return; }
            job.cancel();
            remove_immediately = !job.started.load(Ordering::Acquire);
        }
        if remove_immediately {
            self.active_wiki_jobs.remove(&key);
            for tab in self.tabs.iter_mut() {
                if tab
                    .repo_path
                    .as_ref()
                    .is_some_and(|p| khaslana::wiki::normalize_repo_path_key(p) == key)
                {
                    tab.wiki.recover_stuck_generating_in_memory();
                }
            }
        }
    }

    pub(crate) fn locked_wiki_language(&self) -> Option<Language> {
        self.wiki
            .state
            .as_ref()
            .map(|st| match st.language.as_str() {
                "en" => Language::En,
                _ => Language::ZhCn,
            })
    }

    fn prepare_wiki_ai_context(
        &mut self,
        locked_output: Option<Language>,
        allow_on_branch_mismatch: bool,
    ) -> Option<(PathBuf, String, PathBuf, ChatClient, String, TaskLanguages)> {
        if self.wiki.loading || !self.wiki.loaded {
            return None;
        }
        if self.wiki.paused_for_git_op {
            self.wiki.error = Some(khaslana::ui_i18n::encode(
                messages::GIT_OP_PAUSED_BANNER,
                &[],
            ));
            return None;
        }
        if !allow_on_branch_mismatch && self.wiki.branch_mismatch.is_some() {
            self.wiki.error = Some(khaslana::ui_i18n::encode(
                messages::BRANCH_MISMATCH_GUARD_ERROR,
                &[],
            ));
            return None;
        }
        if !self.ai_settings.is_usable() {
            self.wiki.error = Some(khaslana::ui_i18n::encode(
                khaslana::types::domain_ui_resources::WIKI_AI_NOT_CONFIGURED,
                &[],
            ));
            return None;
        }
        let repo_path = self.repo_path.clone()?;
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        if self.active_wiki_jobs.contains_key(&repo_key) {
            return None;
        }
        let Some(data_dir) = self.storage.data_dir() else {
            self.wiki.error = Some(encode(khaslana::types::domain_ui_resources::WIKI_DATA_DIR_UNAVAILABLE, &[]));
            return None;
        };
        let settings = self.ai_settings.clone();
        let model = settings.model.clone();
        let client = ChatClient::new(settings, self.proxy_settings.clone());
        let output = locked_output.unwrap_or(self.ui_language);
        let languages = TaskLanguages {
            system: self.language_preferences.prompt.resolve(self.ui_language),
            output,
        };
        self.wiki.error = None;
        Some((repo_path, repo_key, data_dir, client, model, languages))
    }

    pub(super) fn register_wiki_job(
        &mut self,
        repo_key: &str,
        kind: WikiJobKind,
        target: &str,
        total: usize,
    ) -> (u64, Arc<AtomicBool>, Arc<AtomicBool>) {
        self.wiki_job_seq = self.wiki_job_seq.wrapping_add(1);
        let job = ActiveWikiJob::new(self.wiki_job_seq, kind, target, total, self.wiki.head_commit_oid.clone());
        let handles = (job.job_id, job.cancel_flag.clone(), job.started.clone());
        self.active_wiki_jobs.insert(repo_key.to_string(), job);
        handles
    }
}

enum JobResult {
    Preview(Option<WikiGenerationEvent>),
    Done(Option<String>),
}

const COST: UiMessage = UiMessage::new("wiki.jobs.cost", "完成 {done} 页，失败 {failed} 页 · 工具 {calls} 次 / {rounds} 轮 · {chars} 字符 · 模型请求 {requests} 次，重试 {retries} 次 · 输入峰值约 {tokens} Token", "{done} pages completed, {failed} failed · {calls} calls in {rounds} rounds · {chars} characters · {requests} requests, {retries} retries · peak input ≈ {tokens} tokens");

// 评估与正文共用限流退避，等待期间仍响应取消，每次调用前由调用方复核提交。
pub(super) fn retry_rate_limit<T>(cancelled: &AtomicBool, mut run: impl FnMut() -> khaslana::Result<T>) -> khaslana::Result<T> {
    let result = run();
    if result.as_ref().is_err_and(is_rate_limit_error) {
        for _ in 0..30 {
            if cancelled.load(Ordering::Acquire) { return result; }
            std::thread::sleep(Duration::from_millis(100));
        }
        if !cancelled.load(Ordering::Acquire) { return run(); }
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_batch_pages_job(
    execution: &Execution,
    repo_path: &Path,
    repo_key: &str,
    data_dir: &Path,
    job_id: u64,
    head: &WikiHead,
    targets: Vec<(String, bool)>,
    mut prepared: HashMap<String, review::PreparedPage>,
    service: &khaslana::GitService,
    client: &ChatClient,
    model: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    tx: &async_channel::Sender<UiEvent>,
) -> khaslana::Result<Option<String>> {
    let commit_oid = head.oid.clone();
    execution.verify(repo_path, head)?;
    let snapshot_db = Some(execution.snapshot.db_path.as_path());
    let mut store = WikiStore::open(data_dir, repo_path)?;
    store.expect_index_generation(&execution.snapshot.db_path, &execution.snapshot.generation)?;
    let catalog = store.load_catalog()?;
    let mut state = store.load_state()?.ok_or_else(workspace_changed)?;
    let mut pages = store.load_pages()?;
    // 有独立取证文件的新章节按需查索引，不需要为了单页重建全仓的符号与调用边聚类。
    let positions: HashMap<_, _> = pages.iter().enumerate().map(|(i, p)| (p.slug.clone(), i)).collect();
    let focused = targets.iter().all(|(slug, _)| {
        catalog.specs.get(slug).is_some_and(|s| !s.evidence.is_empty())
            && positions.get(slug).is_some_and(|&i| pages[i].kind == WikiPageKind::Module && pages[i].cluster_ids.is_empty())
    });
    let overview_only = matches!(targets.as_slice(), [(slug, _)] if slug == "overview");
    let cached = (overview_only && state.outline_commit_oid == commit_oid)
        .then(|| serde_json::from_str::<RepoClusterGraph>(&state.cluster_json).ok()).flatten()
        .filter(|g| g.commit_oid == commit_oid && !g.clusters.is_empty());
    let cluster_graph = match cached {
        Some(graph) => graph,
        // 受限任务仍需从允许的文件重建骨架并检查范围。全仓总览可直接使用当前提交的项目资料。
        None if focused || (overview_only && execution.roots().is_empty()
            && catalog.specs.get("overview").is_none_or(|s| s.roots.is_empty())) => {
            RepoClusterGraph { commit_oid: commit_oid.clone(), ..Default::default() }
        }
        None => build_cluster_graph(repo_path, &commit_oid, snapshot_db)?,
    };
    let mut usage = khaslana::wiki::agent::WikiGenerationStats::default();
    // 预加载全部页面依赖倒排表（CitedFile / CitedSymbol），供增量修补汇总跨模块引用与 1 跳间接变更 Diff。
    let mut deps_by_page = store.load_all_deps()?;

    let total = targets.len();
    let mut done_count = 0usize;
    let mut failed_count = 0usize;
    let mut consecutive_failures = 0usize;

    for (idx, (slug, incremental)) in targets.into_iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            break;
        }
        head.verify(repo_path)?;
        let Some(&page_pos) = positions.get(&slug) else {
            continue;
        };
        let mut page = pages[page_pos].clone();
        let spec = catalog.specs.get(&slug);
        check_page_scope(execution.roots(), spec)?;
        let mut options = execution.options(spec.map(|s| s.roots.as_slice()).unwrap_or_default(),
            spec.map(|s| s.template.as_str()).unwrap_or_default());
        let assessment_error = prepared.remove(&slug).and_then(|page| page.resume(&mut options));
        if page.kind == WikiPageKind::Module {
            options.chapter = catalog.chapter_context(&slug)?;
            options.chapter_summary = spec.map(|s| s.summary.clone());
        }
        if page.kind == WikiPageKind::Overview && !options.policy.is_restricted()
            && catalog.planned_commit_oid == commit_oid
        {
            options.overview_topics = catalog.overview_topics()?;
        }
        if let Some(spec) = spec {
            if !spec.title.is_empty() { page.title = spec.title.clone(); }
            if !spec.summary.is_empty() { page.summary = spec.summary.clone(); }
            if !spec.evidence.is_empty() {
                page.owned_files = spec.evidence.iter().filter(|path| options.policy.allows(path)).cloned().collect();
            }
        }
        // 缩小范围或修改页面规格时不能复用上一版本的正文。
        let incremental = incremental && !catalog.changed_specs.contains(&slug)
            && !catalog.review_required.contains(&slug) && !options.policy.is_restricted();
        execution.verify(repo_path, head)?;
        let prev_status = page.status;
        store.update_page_status(&slug, WikiPageStatus::Generating, "")?;

        send_ui_event(
            tx,
            UiEvent::WikiJobProgress {
                repo_key: repo_key.to_string(),
                job_id,
                current_target: slug.clone(),
                done: idx,
                total,
                phase_message: encode(messages::WAITING_FOR_BODY, &[]),
                delta_content: None,
                reset_preview: true,
                plan_step: None,
                stream_chars: None,
            },
        );

        let inc_base = incremental
            .then(|| page.base_commit_oid.as_str())
            .filter(|s| !s.is_empty());
        let page_deps = deps_by_page.get(&slug).map(Vec::as_slice).unwrap_or(&[]);
        let tx_ev = tx.clone();
        let rk = repo_key.to_string();
        let generate = || {
            generate_wiki_page_with_options(
                &options,
                repo_path,
                &commit_oid,
                snapshot_db,
                Some(data_dir),
                &page,
                page_deps,
                &pages,
                &cluster_graph,
                &state.glossary_summary,
                inc_base,
                service,
                client,
                model,
                languages,
                cancelled,
                |ev| emit_agent_progress(&tx_ev, &rk, job_id, &slug, idx, total, ev),
            )
        };

        let start = Instant::now();
        let attempt_result = if let Some(error) = assessment_error {
            Err(khaslana::types::GitError::Message(error))
        } else {
            retry_rate_limit(cancelled, || {
                execution.verify(repo_path, head)?;
                generate()
            })
        };
        let stats = options.stats();
        let activity = if page.kind == WikiPageKind::Overview { Activity::Overview } else { Activity::Page };
        diagnostics::record(data_dir, job_id, activity, start.elapsed(),
            Status::from_result(&attempt_result, cancelled.load(Ordering::Acquire)), Some(&stats));
        usage.calls += stats.calls;
        usage.rounds += stats.rounds;
        usage.requests += stats.requests;
        usage.retries += stats.retries;
        usage.result_chars += stats.result_chars;
        usage.estimated_tokens = usage.estimated_tokens.max(stats.estimated_tokens);
        match if cancelled.load(Ordering::Acquire) {
            Ok(None)
        } else {
            attempt_result
        } {
            Ok(Some(outcome)) => {
                execution.verify(repo_path, head)?;
                store.save_page_with_evidence(&outcome.page, &outcome.deps, &options.policy.evidence(), &commit_oid, repo_path)?;
                deps_by_page.insert(outcome.page.slug.clone(), outcome.deps);
                if let Some(glossary) = outcome.glossary_summary {
                    execution.verify(repo_path, head)?;
                    state.glossary_summary = glossary;
                    state.updated_at_millis = now_unix_millis();
                    store.save_state(&state)?;
                }
                pages[page_pos] = outcome.page.clone();
                done_count += 1;
                consecutive_failures = 0;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(outcome.page),
                        glossary: (!state.glossary_summary.is_empty())
                            .then(|| state.glossary_summary.clone()),
                    },
                );
            }
            Ok(None) => {
                // 取消时回退当前页至原状态并同步通知 UI，保留已有已完成页面。
                let restore = if !page.markdown.trim().is_empty() {
                    WikiPageStatus::Ready
                } else {
                    prev_status
                };
                store.update_page_status(&slug, restore, "")?;
                let mut reverted = pages[page_pos].clone();
                reverted.status = restore;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(reverted),
                        glossary: None,
                    },
                );
                break;
            }
            Err(err) => {
                let msg = wiki_error_text(err);
                let mut updated = pages[page_pos].clone();
                updated.status = if !updated.markdown.trim().is_empty() {
                    WikiPageStatus::Ready
                } else {
                    WikiPageStatus::Failed
                };
                updated.error_message = msg.clone();
                store.update_page_status(&slug, updated.status, &msg)?;
                failed_count += 1;
                consecutive_failures += 1;
                send_ui_event(
                    tx,
                    UiEvent::WikiPageFinished {
                        repo_key: repo_key.to_string(),
                        job_id,
                        page: Box::new(updated),
                        glossary: None,
                    },
                );
                if consecutive_failures >= execution.prefs.consecutive_failures {
                    return Ok(Some(khaslana::ui_i18n::encode(
                        messages::BATCH_PAUSED_FAILURES,
                        &[("count", &consecutive_failures.to_string())],
                    )));
                }
            }
        }
    }

    let mut protected = store.protected_snapshot_commits()?;
    protected.insert(commit_oid);
    let _ = prune_commit_snapshots(
        data_dir,
        repo_path,
        &protected,
        DEFAULT_MAX_COMMIT_SNAPSHOTS,
    );

    Ok(Some(encode(COST, &[
        ("done", &done_count.to_string()), ("failed", &failed_count.to_string()),
        ("calls", &usage.calls.to_string()), ("rounds", &usage.rounds.to_string()),
        ("requests", &usage.requests.to_string()), ("retries", &usage.retries.to_string()),
        ("chars", &usage.result_chars.to_string()), ("tokens", &usage.estimated_tokens.to_string()),
    ])))
}

#[allow(clippy::too_many_arguments)]
fn run_symbol_note_job(
    execution: &Execution,
    repo_path: &Path,
    repo_key: &str,
    data_dir: &Path,
    job_id: u64,
    head: &WikiHead,
    lens: SymbolLensModel,
    service: &khaslana::GitService,
    client: &ChatClient,
    model: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    tx: &async_channel::Sender<UiEvent>,
) -> khaslana::Result<()> {
    if lens.commit_oid != head.oid {
        return Err(workspace_changed());
    }
    let target_oid = head.oid.clone();
    execution.verify(repo_path, head)?;
    let options = execution.options(&[], "");
    if !options.policy.allows(&lens.file_path) { return Err(workspace_changed()); }
    let snapshot_db = Some(execution.snapshot.db_path.as_path());
    let mut store = WikiStore::open(data_dir, repo_path)?;
    store.expect_index_generation(&execution.snapshot.db_path, &execution.snapshot.generation)?;
    let state = ensure_symbol_wiki(&store, repo_path, head, languages.output, model)?;
    let effective_lens = lens;
    let tx_ev = tx.clone();
    let rk = repo_key.to_string();
    let qn = effective_lens.qualified_name.clone();
    let start = Instant::now();
    let result = generate_symbol_note_with_options(
        &options,
        repo_path,
        &target_oid,
        snapshot_db,
        Some(data_dir),
        &effective_lens,
        &state.glossary_summary,
        service,
        client,
        model,
        languages,
        cancelled,
        |ev| emit_agent_progress(&tx_ev, &rk, job_id, &qn, 0, 1, ev),
    );
    diagnostics::record(data_dir, job_id, Activity::Symbol, start.elapsed(),
        Status::from_result(&result, cancelled.load(Ordering::Acquire)), Some(&options.stats()));
    if let Some(note) = result? && !cancelled.load(Ordering::Acquire) {
        execution.verify(repo_path, head)?;
        store.save_symbol_note(&note)?;
        send_ui_event(
            tx,
            UiEvent::WikiSymbolNoteFinished {
                repo_key: repo_key.to_string(),
                job_id,
                note: Box::new(note),
            },
        );
    }
    Ok(())
}

pub(super) fn emit_agent_progress(
    tx: &async_channel::Sender<UiEvent>,
    repo_key: &str,
    job_id: u64,
    target: &str,
    done: usize,
    total: usize,
    event: WikiAgentEvent,
) {
    let (phase_message, delta_content, reset_preview, stream_chars) = match event {
        WikiAgentEvent::RequestStarted => (String::new(), None, true, None),
        WikiAgentEvent::Progress(msg) => (msg, None, false, None),
        WikiAgentEvent::ToolActivity(query) => (encode(messages::TOOL_QUERY, &[("query", &query)]), None, false, None),
        WikiAgentEvent::Delta { content: Some(delta), .. } => (String::new(), Some(delta), false, None),
        WikiAgentEvent::ThinkingChars(chars) if chars > 0 => (String::new(), None, false, Some((0, chars))),
        WikiAgentEvent::Delta { content: None, .. } | WikiAgentEvent::ThinkingChars(_) => return,
    };
    send_ui_event(tx, UiEvent::WikiJobProgress {
        repo_key: repo_key.to_string(), job_id, current_target: target.to_string(), done, total,
        phase_message, delta_content, reset_preview, plan_step: None, stream_chars,
    });
}

/// 仅转发规划阶段、脱敏工具摘要和流式字符数，未校验的模型回复不进入预览。
pub(super) fn emit_plan_activity(
    tx: &async_channel::Sender<UiEvent>,
    repo_key: &str,
    job_id: u64,
    activity: khaslana::wiki::agent::WikiPlanActivity,
) {
    use khaslana::wiki::agent::WikiPlanActivity;
    let (done, total, phase_message, reset_preview, plan_step, stream_chars) = match activity {
        WikiPlanActivity::Stage { step, done, total, message } => (done, total, message, false, Some(step), None),
        WikiPlanActivity::ToolActivity(summary) => {
            return emit_agent_progress(tx, repo_key, job_id, "", 0, 0, WikiAgentEvent::ToolActivity(summary));
        }
        WikiPlanActivity::RequestStarted => (0, 0, String::new(), true, None, None),
        WikiPlanActivity::StreamChars { content_chars, reasoning_chars } => {
            (0, 0, String::new(), false, None, Some((content_chars, reasoning_chars)))
        }
    };
    send_ui_event(tx, UiEvent::WikiJobProgress {
        repo_key: repo_key.to_string(),
        job_id,
        current_target: String::new(),
        done,
        total,
        phase_message,
        delta_content: None,
        reset_preview,
        plan_step,
        stream_chars,
    });
}

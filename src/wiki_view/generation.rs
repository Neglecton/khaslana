//! 用户发起规划或生成时固定模型、分析范围和提交，保存设置不调用模型。
use super::*;
use super::jobs::WikiJob;
use khaslana::ai::AiProviderSettings;
use khaslana::ui_i18n::{UiMessage, encode};
use khaslana::wiki::access::WikiAccessPolicy;
use khaslana::wiki::agent::WikiGenerationOptions;
use khaslana::wiki::planning::{PlanConfig, PlanPreview, plan_catalog};
use khaslana::wiki::preferences::WikiAiPreferences;

const INVALID: UiMessage = UiMessage::new("wiki.ai.service.invalid", "请使用不含凭据、查询参数或片段的 HTTP(S) 服务地址。", "Use an HTTP(S) service URL without credentials, query parameters or fragments.");
const EXPIRED: UiMessage = UiMessage::new("wiki.plan.expired", "规划依据或模型设置已变化，请重新预览。", "Planning inputs or model settings changed. Preview the plan again.");
const UNSAFE_SCOPE: UiMessage = UiMessage::new("wiki.ai.scope.unavailable", "当前范围未覆盖页面的生成依据，请重新规划独立页面。", "The current scope excludes this page’s sources. Plan a separate page.");
const SAVED: UiMessage = UiMessage::new("wiki.plan.saved", "已保存本仓库的目录设置。", "Saved the directory settings for this repository.");

pub(super) fn service_url(settings: &AiProviderSettings) -> Option<url::Url> {
    let url = url::Url::parse(&settings.normalized_base_url()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() || !url.username().is_empty()
        || url.password().is_some() || url.query().is_some() || url.fragment().is_some() { return None; }
    Some(url)
}

fn hard_roots(config: &PlanConfig) -> Vec<String> {
    if !config.restrict { return Vec::new(); }
    let mut roots = config.roots.clone();
    roots.sort();
    roots.dedup();
    roots
}

#[derive(Clone, Debug)]
pub(crate) struct PlanSource {
    pub config: PlanConfig,
    pub revision: WikiRevision,
    pub generation: String,
    prompt: String,
    retries: usize,
    budget: khaslana::wiki::preferences::WikiBudget,
    languages: TaskLanguages,
    model: String,
}

#[derive(Clone, Debug)]
pub(crate) enum WikiGenerationEvent {
    Review(Box<review::SplitReview>),
    Writing { tab: RepoTabId, key: String, job: u64, total: usize, published: Option<Box<PublishedWiki>> },
    Saved { tab: RepoTabId, key: String, job: u64, previous: WikiRevision, version: u64, config: PlanConfig },
    Preview { tab: RepoTabId, key: String, job: u64, preview: Box<PlanPreview>, source: Box<PlanSource> },
    Applied { tab: RepoTabId, key: String, job: u64, overview: bool, published: Box<PublishedWiki> },
}

#[derive(Clone, Debug)]
pub(crate) struct PublishedWiki {
    revision: WikiRevision,
    catalog: khaslana::wiki::catalog::WikiCatalog,
    pages: Vec<WikiPageRecord>,
    state: WikiStateRecord,
    config: PlanConfig,
    split_slug: Option<String>,
}

impl WikiTabState {
    fn install_published(&mut self, published: &PublishedWiki) {
        // 后续总览会立即更新库版本，此处使用同一写锁下读回的正式目录，避免并发加载失效。
        self.invalidate_workspace_load();
        self.revision = Some(published.revision.clone());
        self.last_checked = self.revision.clone();
        self.catalog = published.catalog.clone();
        self.plan_config = published.config.clone();
        self.state = Some(published.state.clone());
        if published.split_slug.is_none() {
            self.branch_mismatch = None;
            self.outline_drift = None;
        }
        self.install_pages(published.pages.clone());
    }
}

#[derive(Clone)]
pub(super) struct Execution {
    pub prefs: WikiAiPreferences,
    pub snapshot: WikiSnapshot,
    roots: Vec<String>,
    cancel: Arc<AtomicBool>,
}

impl Execution {
    pub(super) fn options(&self, roots: &[String], template: &str) -> WikiGenerationOptions {
        let policy = WikiAccessPolicy::new(self.roots.clone(), self.cancel.clone()).narrowed(roots);
        WikiGenerationOptions { preferences: self.prefs.clone(), policy, template: template.into(), ..Default::default() }
    }

    pub(super) fn verify(&self, repo: &Path, head: &WikiHead) -> khaslana::Result<()> {
        if self.cancel.load(Ordering::Acquire) || self.snapshot.commit_oid != head.oid
            || !self.snapshot.is_current()? { return Err(workspace_changed()); }
        head.verify(repo)
    }
}

impl RepositoryView {
    pub(crate) fn invalidate_wiki_service_if_changed(&mut self, settings: &AiProviderSettings) {
        if settings.enabled == self.ai_settings.enabled && settings.api_type == self.ai_settings.api_type
            && service_url(&self.ai_settings) == service_url(settings) { return; }
        for job in self.active_wiki_jobs.values_mut().filter(|j| !j.is_maintenance()) {
            job.cancel();
        }
        for tab in &mut self.tabs {
            tab.wiki.plan_source = None;
            tab.wiki.plan_preview = None;
            if tab.wiki.split_review.take().is_some() { tab.wiki.knowledge.close_plan(); }
        }
    }

    pub(super) fn dismiss_wiki_plan(&mut self) {
        self.wiki.split_review = None;
        self.wiki.plan_preview = None;
        self.wiki.plan_source = None;
        self.wiki.knowledge.close_plan();
    }

    pub(super) fn request_wiki_plan(&mut self, config: PlanConfig) {
        self.start_wiki_job(WikiJob::Plan(config));
    }

    pub(super) fn request_wiki_split(&mut self, slug: String) {
        if !self.wiki.knowledge.open || self.wiki.knowledge.split_slug.as_ref() != Some(&slug)
            || self.wiki.branch_mismatch.is_some() || self.active_wiki_job().is_some() { return; }
        self.start_wiki_job(WikiJob::Split(self.wiki.plan_config.clone(), slug));
        if self.active_wiki_job().is_none() {
            self.wiki.knowledge.error = self.wiki.error.clone().or_else(|| Some(encode(EXPIRED, &[])));
            self.wiki.knowledge.preview_failed = true;
        }
    }

    pub(super) fn apply_wiki_plan(&mut self, generate_overview: bool) {
        let (Some(source), Some(preview)) = (self.wiki.plan_source.clone(), self.wiki.plan_preview.clone()) else { return };
        let prefs = &self.wiki_ai_preferences;
        if preview.split_slug != self.wiki.knowledge.split_slug
            || preview.split_slug.is_some() && (generate_overview || self.wiki.plan_config != source.config)
            || self.wiki.revision.as_ref() != Some(&source.revision)
            || self.wiki.snapshot.as_ref().is_none_or(|s| s.generation != source.generation)
            || prefs.compose("outline", "") != source.prompt || prefs.outline_retries != source.retries || prefs.page != source.budget
            || source.model != self.ai_settings.model || source.languages.system != self.language_preferences.prompt.resolve(self.ui_language)
            || source.languages.output != self.locked_wiki_language().unwrap_or(self.ui_language) {
            self.wiki.error = Some(encode(EXPIRED,&[]));
            return;
        }
        self.start_wiki_job(WikiJob::Apply(Box::new(preview), source, generate_overview));
    }

    pub(super) fn save_wiki_plan_config(&mut self, config: PlanConfig) {
        let set_err = |this: &mut Self, err: String| {
            this.wiki.error = Some(err.clone());
            if this.wiki.knowledge.open {
                this.wiki.knowledge.error = Some(err);
            }
        };
        if let Err(err) = config.validate() { set_err(self, wiki_error_text(err)); return; }
        let (Some(tab), Some(key), Some(path), Some(revision)) = (self.active_tab_id(), self.active_wiki_repo_key(),
            self.repo_path.clone(), self.wiki.revision.clone()) else { set_err(self, encode(EXPIRED, &[])); return; };
        let Some(data) = self.storage.data_dir() else {
            set_err(self, encode(khaslana::types::domain_ui_resources::WIKI_DATA_DIR_UNAVAILABLE, &[]));
            return;
        };
        if self.active_wiki_job().is_some() || !self.wiki.ready_to_write() { return; }
        let (job_id, cancel, started) = self.register_wiki_job(&key, WikiJobKind::Save, "", 1);
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            started.store(true, Ordering::Release);
            let result = wiki_task_result(|| {
                let policy = WikiAccessPolicy::new(hard_roots(&config), cancel.clone());
                config.validate_for_commit(&path, &revision.head.oid, &policy)?;
                let _lock = khaslana::wiki::store::acquire_wiki_write_lock(&data, &path)?;
                let store = WikiStore::open_if_exists(&data, &path)?;
                revision.verify(&path, store.as_ref())?;
                let mut store = match store { Some(store) => store, None => WikiStore::open(&data, &path)? };
                let value = serde_json::to_string(&config).map_err(|_| workspace_changed())?;
                policy.check()?;
                store.save_plan_config(&value)?;
                // 首次保存会创建库。写锁内读回实际值和新版本，下一次预览无需等待整仓重载。
                if store.load_plan_config()?.as_deref() != Some(value.as_str()) { return Err(workspace_changed()); }
                store.data_version()
            });
            let event = match result {
                Ok(version) => UiEvent::WikiGeneration(Box::new(WikiGenerationEvent::Saved {
                    tab, key, job: job_id, previous: revision, version, config,
                })),
                Err(error) => UiEvent::WikiJobCompleted { repo_key: key, job_id, summary: None, error: Some(error), cleared: None },
            };
            send_ui_event(&tx, event);
        });
    }

    pub(super) fn wiki_job_roots(&mut self, job: &WikiJob) -> Option<Vec<String>> {
        if service_url(&self.ai_settings).is_none() {
            self.wiki.error = Some(encode(INVALID, &[]));
            return None;
        }
        // 未保存的草稿可以直接预览，应用时生成总览也必须沿用该草稿的范围。
        let config = match job {
            WikiJob::Plan(config) | WikiJob::Split(config, _) => config,
            WikiJob::Apply(_, source, _) => &source.config,
            _ => &self.wiki.plan_config,
        };
        if let Err(err) = config.validate() {
            self.wiki.error = Some(wiki_error_text(err));
            return None;
        }
        let roots = hard_roots(config);
        let path = match job {
            WikiJob::File(path) => Some(path),
            WikiJob::Symbol(lens) => Some(&lens.file_path),
            _ => None,
        };
        if path.is_some_and(|p| !WikiAccessPolicy::new(roots.clone(), Arc::default()).allows(p)) {
            self.wiki.error = Some(encode(UNSAFE_SCOPE, &[]));
            return None;
        }
        Some(roots)
    }

    pub(super) fn wiki_execution(&self, roots: Vec<String>, cancel: Arc<AtomicBool>, snapshot: WikiSnapshot) -> Execution {
        Execution { prefs: self.wiki_ai_preferences.clone(), snapshot, roots, cancel }
    }

    pub(crate) fn record_plan_failure(&mut self, job: &ActiveWikiJob, error: Option<&str>) -> bool {
        if !self.wiki.knowledge.open || !matches!(job.kind, WikiJobKind::Plan | WikiJobKind::Save | WikiJobKind::Apply)
            || self.wiki.head_commit_oid != job.head_oid || job.cancel_flag.load(Ordering::Acquire)
        { return false; }
        // 刷新工作区会清空全局错误，保留表单失败原因直到用户修改或重试。
        self.wiki.knowledge.error = error.map(str::to_owned);
        self.wiki.knowledge.preview_failed = job.kind == WikiJobKind::Plan && error.is_some();
        self.main_mode == MainMode::Wiki
    }

    fn install_wiki_catalog(&mut self, key: &str, published: &PublishedWiki) {
        for target in &mut self.tabs {
            if !target.wiki.loaded || target.wiki.head_commit_oid != published.revision.head.oid
                || !target.repo_path.as_ref().is_some_and(|p| khaslana::wiki::normalize_repo_path_key(p) == key)
                || target.wiki.pending_entry.is_some() { continue; }
            target.wiki.install_published(published);
        }
    }

    pub(crate) fn handle_wiki_generation(&mut self, event: WikiGenerationEvent, cx: &mut Context<Self>) {
        match event {
            WikiGenerationEvent::Review(review) => self.receive_split_review(review),
            WikiGenerationEvent::Writing { tab, key, job, total, published } => {
                let Some(active) = self.active_wiki_jobs.get_mut(&key) else { return };
                if active.job_id != job || active.kind != WikiJobKind::Pages || active.cancel_flag.load(Ordering::Acquire) { return; }
                active.begin_writing(total);
                if let Some(published) = published {
                    self.install_wiki_catalog(&key, &published);
                    self.with_tab_context(tab, |this| {
                        if this.wiki.revision.as_ref() == Some(&published.revision)
                            && this.active_wiki_repo_key().as_ref() == Some(&key)
                            && let Some(slug) = &published.split_slug
                            && matches!(&this.wiki.active_view, WikiActiveView::Module(active) if active == slug) {
                            this.reveal_wiki_split(slug);
                        }
                    });
                }
            }
            WikiGenerationEvent::Saved { tab, key, job, previous, version, config } => {
                if !self.active_wiki_jobs.get(&key).is_some_and(|j| j.job_id == job && j.kind == WikiJobKind::Save) { return; }
                self.active_wiki_jobs.remove(&key);
                let show_toast = self.with_tab_context(tab, |this| {
                    let Some(path) = this.repo_path.clone().filter(|path| khaslana::wiki::normalize_repo_path_key(path) == key) else { return false; };
                    if this.wiki.revision.as_ref() != Some(&previous) || this.wiki.loading {
                        this.load_ready_wiki(tab, path, None);
                        return false;
                    }
                    let wiki = &mut this.wiki;
                    wiki.invalidate_workspace_load();
                    wiki.revision = Some(WikiRevision { data_version: Some(version), ..previous });
                    wiki.last_checked = wiki.revision.clone();
                    wiki.catalog.data_version = version;
                    wiki.plan_config = config;
                    wiki.knowledge.saved = true;
                    wiki.knowledge.error = None;
                    wiki.error = None;
                    true
                });
                if show_toast == Some(true) && self.active_tab_id() == Some(tab) {
                    self.notify_toast(crate::AppToastKind::Success, encode(SAVED, &[]), cx);
                }
            }
            WikiGenerationEvent::Preview { tab, key, job, source, preview } => {
                if !self.active_wiki_jobs.get(&key).is_some_and(|j| j.job_id == job && j.kind == WikiJobKind::Plan) { return; }
                let Some(active) = self.active_wiki_jobs.remove(&key) else { return };
                if active.cancel_flag.load(Ordering::Acquire) { return; }
                self.with_tab_context(tab, |this| {
                    if this.active_wiki_repo_key().as_deref() != Some(&key) || !this.wiki.knowledge.open { return; }
                    if preview.split_slug != this.wiki.knowledge.split_slug { return; }
                    if source.model != this.ai_settings.model || this.wiki.revision.as_ref() != Some(&source.revision)
                        || this.wiki.snapshot.as_ref().is_none_or(|s| s.generation != source.generation) {
                        this.wiki.knowledge.error = Some(encode(EXPIRED, &[]));
                        if !this.wiki.loading { this.ensure_wiki_loaded(); }
                        return;
                    }
                    this.wiki.knowledge.error = None;
                    this.wiki.plan_source = Some(*source);
                    this.wiki.plan_preview = Some(*preview);
                });
            }
            WikiGenerationEvent::Applied { tab, key, job, overview, published } => {
                let Some(active) = self.active_wiki_jobs.get_mut(&key) else { return };
                if active.job_id != job || active.kind != WikiJobKind::Apply || active.cancel_flag.load(Ordering::Acquire) {
                    return;
                }
                if overview { active.begin_overview(); }
                self.install_wiki_catalog(&key, &published);
                self.with_tab_context(tab, |this| {
                    if this.active_wiki_repo_key().as_deref() != Some(key.as_str()) { return; }
                    this.dismiss_wiki_plan();
                    if this.wiki.revision.as_ref() == Some(&published.revision) {
                        if let Some(slug) = &published.split_slug {
                            this.reveal_wiki_split(slug);
                        } else if overview {
                            this.wiki_open_module_page("overview".into(), false);
                        }
                    }
                    if this.wiki.find_open { this.refresh_wiki_find(false); }
                });
            }
        }
    }
}

pub(super) fn check_page_scope(roots: &[String], spec: Option<&khaslana::wiki::catalog::PageSpec>) -> khaslana::Result<()> {
    if roots.is_empty() { return Ok(()); }
    let allowed = WikiAccessPolicy::new(roots.to_vec(), Arc::default());
    if spec.is_some_and(|s| !s.roots.is_empty() && s.roots.iter().all(|root| allowed.allows(root))) { return Ok(()); }
    Err(khaslana::types::GitError::Localized(khaslana::ui_i18n::LocalizedMessage::new(UNSAFE_SCOPE,&[])))
}

impl Execution {
    pub(super) fn roots(&self) -> &[String] { &self.roots }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn preview(&self, path: &Path, data_dir: &Path, key: String, tab: RepoTabId, job: u64, revision: WikiRevision,
        config: PlanConfig, split: Option<&str>, store: Option<&WikiStore>, languages: TaskLanguages, model: String, client: &ChatClient,
        tx: &async_channel::Sender<UiEvent>,
    ) -> khaslana::Result<Option<WikiGenerationEvent>> {
        let db = &self.snapshot.db_path;
        let pages = store.map(WikiStore::load_pages).transpose()?.unwrap_or_default();
        let catalog = store.map(WikiStore::load_catalog).transpose()?.unwrap_or_default();
        let mut options = self.options(&[], "");
        let (tx_progress, repo_key_progress, cancel_progress) = (tx.clone(), key.clone(), self.cancel.clone());
        options.progress = Some(Arc::new(move |message| {
            // 阶段已由 activity 单独上报，避免用量栏重复展示同一条规划消息。
            if !cancel_progress.load(Ordering::Acquire)
                && !khaslana::ui_i18n::message_key(&message).is_some_and(|k| k.starts_with("wiki.planning."))
            {
                jobs::emit_agent_progress(&tx_progress, &repo_key_progress, job, "", 0, 0, WikiAgentEvent::Progress(message));
            }
        }));
        let (tx_act, repo_key_act, cancel_act) = (tx.clone(), key.clone(), self.cancel.clone());
        options.activity = Some(Arc::new(move |activity| {
            if !cancel_act.load(Ordering::Acquire) {
                jobs::emit_plan_activity(&tx_act, &repo_key_act, job, activity);
            }
        }));
        self.verify(path,&revision.head)?;
        // 预览按需取证，完整聚类仅在确认发布后构建。
        use khaslana::wiki::diagnostics::{self, Activity, Status};
        let start = std::time::Instant::now();
        let result = if let Some(slug) = split {
            let state = store.ok_or_else(workspace_changed)?.load_state()?.ok_or_else(workspace_changed)?;
            if !state.branch_name.is_empty() && state.branch_name != revision.head.branch { return Err(workspace_changed()); }
            check_page_scope(self.roots(), catalog.specs.get(slug))?;
            khaslana::wiki::planning::plan_chapter_split(path, &revision.head.oid, Some(db), &catalog, &pages,
                &config, slug, client, languages, &options, &self.cancel)
        } else {
            plan_catalog(path,&revision.head.oid,Some(db),&Default::default(),&catalog,&pages,&config,client,languages,&options,&self.cancel)
        };
        diagnostics::record(data_dir, job, Activity::Plan, start.elapsed(),
            Status::from_result(&result, self.cancel.load(Ordering::Acquire)), Some(&options.stats()));
        let Some(preview) = result? else { return Ok(None) };
        self.verify(path,&revision.head)?;
        revision.verify(path,store)?;
        let source = PlanSource { config, revision, generation:self.snapshot.generation.clone(),
            prompt:self.prefs.compose("outline",""), retries:self.prefs.outline_retries, budget:self.prefs.page, languages, model };
        Ok(Some(WikiGenerationEvent::Preview { tab, key, job, preview:Box::new(preview), source:Box::new(source) }))
    }

    pub(super) fn publish(&self, path: &Path, data: &Path, source: &PlanSource, preview: &PlanPreview) -> khaslana::Result<PublishedWiki> {
        let head = &source.revision.head;
        let store = WikiStore::open_if_exists(data,path)?;
        source.revision.verify(path,store.as_ref())?;
        self.verify(path,head)?;
        let pages = store.as_ref().map(WikiStore::load_pages).transpose()?.unwrap_or_default();
        let catalog = store.as_ref().map(WikiStore::load_catalog).transpose()?.unwrap_or_default();
        preview.validate_source(path,&head.oid,&catalog,&pages,&source.config)?;
        let mut store = match store { Some(store) => store, None => WikiStore::open(data,path)? };
        store.expect_index_generation(&self.snapshot.db_path,&source.generation)?;
        if let Some(slug) = &preview.split_slug {
            check_page_scope(self.roots(), catalog.specs.get(slug))?;
            let state = store.load_state()?.ok_or_else(workspace_changed)?;
            if !state.branch_name.is_empty() && state.branch_name != head.branch { return Err(workspace_changed()); }
            self.verify(path, head)?;
            store.apply_chapter_split(preview)?;
        } else {
            let graph = build_cluster_graph(path,&head.oid,Some(&self.snapshot.db_path))?;
            let state = WikiStateRecord {
                repo_path:path.to_string_lossy().into_owned(), branch_name:head.branch.clone(), outline_commit_oid:head.oid.clone(),
                language:source.languages.output.kit_locale().to_string(), model:source.model.clone(),
                cluster_json:serde_json::to_string(&graph).map_err(|_| workspace_changed())?,
                outline_json:serde_json::to_string(&preview.catalog.nodes).map_err(|_| workspace_changed())?,
                updated_at_millis:now_unix_millis(), ..Default::default()
            };
            self.verify(path,head)?;
            store.apply_catalog(&state,&preview.catalog,&preview.new_pages,&preview.initial_deps)?;
        }
        PublishedWiki::read(&store, head, &source.config, preview.split_slug.clone())
    }
}

impl PublishedWiki {
    pub(super) fn read(store: &WikiStore, head: &WikiHead, config: &PlanConfig, split_slug: Option<String>) -> khaslana::Result<Self> {
        let catalog = store.load_catalog()?;
        Ok(PublishedWiki {
            revision: WikiRevision { head: head.clone(), data_version: Some(catalog.data_version) },
            catalog, pages: store.load_pages()?, state: store.load_state()?.ok_or_else(workspace_changed)?,
            config: config.clone(), split_slug,
        })
    }
}

#[cfg(test)]
#[path = "../tests/wiki_authorization.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/wiki_generation_flow.rs"]
mod flow_tests;

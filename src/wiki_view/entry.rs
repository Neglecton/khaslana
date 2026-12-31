//! 进入 Wiki 前只读探测，不提前切仓、清选区或消费分支浏览返回标记。
use super::*;
use khaslana::code_index::{IndexAvailability, ensure_wiki_index, probe_index};
use khaslana::ui_i18n::{UiMessage, encode, format as message, resolve, text};
use khaslana::wiki::workspace::load_existing_workspace;

const FILTER: UiMessage = UiMessage::new("wiki.entry.filter", "筛选文件或符号", "Filter files or symbols");
const CREATE: UiMessage = UiMessage::new("wiki.entry.create", "创建代码索引？", "Create a code index?");
const DESCRIPTION: UiMessage = UiMessage::new("wiki.entry.description", "仓库 {path}\n分支 {branch} · 提交 {commit}\n\n需要创建或更新本地代码索引才能打开 Wiki。已有的有效结果会复用。此操作不会向 AI 发送源码，也不会改变自动索引开关。", "Repository {path}\nBranch {branch} · Commit {commit}\n\nWiki needs a local code index. Existing results will be reused where possible. No code will be sent to AI and automatic indexing will remain unchanged.");
const ACCEPT: UiMessage = UiMessage::new("wiki.entry.accept", "创建并打开", "Create and open");
const BACK: UiMessage = UiMessage::new("wiki.entry.back", "返回", "Back");
const INCOMPLETE: UiMessage = UiMessage::new("wiki.entry.incomplete", "部分文件未完成索引。请检查文件或重新尝试。", "Some files could not be indexed. Check the files or try again.");
const LIMIT: UiMessage = UiMessage::new("wiki.entry.limit", "超过 {limit} 个文件的索引上限，无法建立完整索引。", "The repository exceeds the {limit}-file indexing limit. A complete index cannot be built.");
const NOT_FOUND: UiMessage = UiMessage::new("wiki.entry.missing", "目标在当前提交中不可用。", "The target is unavailable in the current commit.");
const CHECK: UiMessage = UiMessage::new("wiki.entry.progress", "正在检查并准备代码索引…", "Checking and preparing the code index…");
const PROGRESS_HINT: UiMessage = UiMessage::new("wiki.entry.progress_hint", "正在本地解析仓库代码以支持符号跳转与精准查证，完成后将自动打开 Wiki。可随时返回原页面。", "Indexing repository code locally for symbol navigation and evidence checks. Wiki will open automatically when ready, or you can go back anytime.");
const RETRY: UiMessage = UiMessage::new("wiki.entry.retry", "重试", "Retry");

pub(crate) fn entry_filter_message() -> UiMessage { FILTER }

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WikiEnterTarget {
    Home,
    Return,
    Page(String),
    Symbol(String),
    File(String),
    Source { path: String, line: Option<u32>, commit: Option<String> },
}

#[derive(Clone, Debug)]
struct Request {
    id: u64,
    source: RepoTabId,
    mode: MainMode,
    tab: RepoTabId,
    path: PathBuf,
    target: WikiEnterTarget,
    cancelled: Arc<AtomicBool>,
    approved: Option<WikiHead>,
}

#[derive(Clone, Debug)]
pub(crate) enum WikiEntryEvent {
    Progress(u64, String, usize, usize),
    Confirm(u64, WikiHead),
    Ready(u64, WikiHead, WikiSnapshot, WikiEnterTarget),
    Failed(u64, String, bool),
}

#[derive(Default)]
pub(crate) struct WikiEntryState {
    seq: u64,
    request: Option<Request>,
    confirm: Option<WikiHead>,
    progress: Option<(String, usize, usize)>,
    error: Option<(String, bool)>,
}

impl WikiEntryState {
    pub(crate) fn involves(&self, id: RepoTabId) -> bool {
        self.request.as_ref().is_some_and(|r| r.source == id || r.tab == id)
    }
}

fn same_source(path: &Path, file: &str, source: Option<&str>, target: &str) -> bool {
    let Ok(repo) = khaslana::GitService::open_repository(path) else { return false };
    let blob = |commit: &str| {
        let oid = git2::Oid::from_str_ext(commit, repo.object_format()).ok()?;
        let tree = repo.find_commit(oid).ok()?.tree().ok()?;
        let entry = tree.get_path(Path::new(file)).ok()?;
        (entry.kind() == Some(git2::ObjectType::Blob) && entry.filemode() != 0o120000).then(|| entry.id())
    };
    let Some(expected) = blob(target) else { return false };
    match source {
        Some(commit) => blob(commit) == Some(expected),
        // 差异和追溯没有完整的来源提交时，仅对已确认干净、仍指向同一 HEAD 的文件使用行号。
        None => repo.head().and_then(|h| h.peel_to_commit()).is_ok_and(|c| c.id().to_string() == target)
            && repo.status_file(Path::new(file)).is_ok_and(|s| s.is_empty()),
    }
}

fn check_entry(req: &Request, tx: &async_channel::Sender<UiEvent>) -> khaslana::Result<WikiEntryEvent> {
    let data = khaslana::storage::active_data_dir().ok_or_else(workspace_changed)?;
    let head = WikiHead::read(&req.path)?;
    if req.approved.as_ref().is_some_and(|h| *h != head) { return Err(workspace_changed()); }
    let mut status = probe_index(&data, &req.path, &head.oid)?;
    let mut attempted = false;
    let mut waited = 0;
    let mut progress = |p: IndexProgress| send_ui_event(tx, UiEvent::WikiEntry(Box::new(
        WikiEntryEvent::Progress(req.id, p.message, p.done, p.total),
    )));
    loop {
        if req.cancelled.load(Ordering::Acquire) || head != WikiHead::read(&req.path)? {
            return Err(workspace_changed());
        }
        match status {
            IndexAvailability::Ready => break,
            IndexAvailability::NeedsConfirmation if req.approved.is_none() => return Ok(WikiEntryEvent::Confirm(req.id, head)),
            IndexAvailability::LimitExceeded => return Ok(WikiEntryEvent::Failed(req.id, encode(LIMIT,
                &[("limit", &khaslana::code_index::MAX_INDEX_FILES.to_string())]), false)),
            IndexAvailability::Building => {
                // 注册为共享任务的等待者。若生产者退出，在同一授权范围内接续或重新确认。
                if waited >= 10 { return Ok(WikiEntryEvent::Failed(req.id, encode(INCOMPLETE,&[]), true)); }
                waited += 1;
                send_ui_event(tx, UiEvent::WikiEntry(Box::new(WikiEntryEvent::Progress(req.id, encode(CHECK,&[]), 0, 0))));
                status = ensure_wiki_index(&data, &req.path, &head.oid, req.approved.is_some(), &req.cancelled, &mut progress)?;
            }
            _ if attempted => return Ok(WikiEntryEvent::Failed(req.id, encode(INCOMPLETE,&[]), true)),
            _ => {
                attempted = true;
                send_ui_event(tx, UiEvent::WikiEntry(Box::new(WikiEntryEvent::Progress(req.id, encode(CHECK,&[]), 0, 0))));
                status = ensure_wiki_index(&data, &req.path, &head.oid, req.approved.is_some(), &req.cancelled, &mut progress)?;
            }
        }
    }
    let snapshot = WikiSnapshot::existing(&data, &req.path, &head.oid)?;
    let mut target = req.target.clone();
    if let WikiEnterTarget::Source { path, line, commit } = &mut target
        && line.is_some() && !same_source(&req.path, path, commit.as_deref(), &head.oid) {
        *line = None;
    }
    if head != WikiHead::read(&req.path)? { return Err(workspace_changed()); }
    Ok(WikiEntryEvent::Ready(req.id, head, snapshot, target))
}

impl RepositoryView {
    pub(crate) fn request_enter_wiki(&mut self, tab_id: RepoTabId, target: WikiEnterTarget) {
        let Some(source) = self.active_tab_id() else { return };
        let Some(tab) = self.tab(tab_id) else { return };
        if tab.remote_workspace.is_some() { self.remote_unsupported(); return; }
        let Some(path) = tab.repo_path.clone() else { return };
        if self.wiki_entry.request.as_ref().is_some_and(|r| r.tab == tab_id && r.target == target) { return; }
        self.cancel_wiki_entry();
        self.close_popup_menus();
        self.code_search_palette = None;
        let request = Request {
            id: 0, source, mode: self.main_mode, tab: tab_id, path, target,
            cancelled: Arc::new(AtomicBool::new(false)), approved: None,
        };
        self.run_wiki_entry(request);
    }

    fn run_wiki_entry(&mut self, mut req: Request) {
        self.wiki_entry.seq = self.wiki_entry.seq.wrapping_add(1);
        req.id = self.wiki_entry.seq;
        self.wiki_entry.request = Some(req.clone());
        self.wiki_entry.error = None;
        // 立即反馈进入探测状态，消除后台检查索引期间界面毫无响应的“假死感”。
        self.status = encode(CHECK, &[]);
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Long, move || {
            let result = wiki_task_result(|| check_entry(&req, &tx));
            if !req.cancelled.load(Ordering::Acquire) {
                send_ui_event(&tx, UiEvent::WikiEntry(Box::new(result.unwrap_or_else(|err| WikiEntryEvent::Failed(req.id, err, true)))));
            }
        });
    }

    pub(crate) fn cancel_wiki_entry(&mut self) {
        if let Some(request) = self.wiki_entry.request.take() { request.cancelled.store(true, Ordering::Release); }
        self.wiki_entry.confirm = None;
        self.wiki_entry.progress = None;
        self.wiki_entry.error = None;
        if khaslana::ui_i18n::message_key(&self.status).as_deref() == Some(CHECK.key) {
            self.status.clear();
        }
        if self.active_dialog == Some(DialogState::WikiIndexPrompt) {
            self.active_dialog = None;
            self.request_overlay_focus_restore();
        }
    }

    pub(crate) fn handle_wiki_entry(&mut self, event: WikiEntryEvent, cx: &mut Context<Self>) {
        let id = match &event {
            WikiEntryEvent::Progress(id, ..) | WikiEntryEvent::Confirm(id, ..) |
            WikiEntryEvent::Ready(id, ..) | WikiEntryEvent::Failed(id, ..) => *id,
        };
        let Some(req) = self.wiki_entry.request.as_ref().filter(|r| r.id == id).cloned() else { return };
        if self.active_tab_id() != Some(req.source) || self.main_mode != req.mode
            || !self.tab(req.tab).is_some_and(|tab| tab.remote_workspace.is_none() && tab.repo_path.as_ref() == Some(&req.path))
            || self.active_dialog.as_ref().is_some_and(|d| *d != DialogState::WikiIndexPrompt) || self.settings_center.is_some() {
            self.cancel_wiki_entry();
            return;
        }
        match event {
            WikiEntryEvent::Progress(_, phase, done, total) => self.wiki_entry.progress = Some((phase, done, total)),
            WikiEntryEvent::Confirm(_, head) => self.wiki_entry.confirm = Some(head),
            WikiEntryEvent::Failed(_, error, retry) => self.wiki_entry.error = Some((error, retry)),
            WikiEntryEvent::Ready(_, head, snapshot, target) => {
                let built = self.wiki_entry.progress.is_some();
                self.cancel_wiki_entry();
                self.activate_tab(req.tab);
                if self.active_tab_id() != Some(req.tab) || self.repo_path.as_ref() != Some(&req.path) { return; }
                self.close_popups();
                self.main_mode = MainMode::Wiki;
                self.browse.return_mode = None;
                self.code_selection.clear();
                if built { self.refresh_code_index_stats(); }
                if self.wiki.loaded && self.wiki.revision.as_ref().is_some_and(|r| r.head == head)
                    && self.wiki.snapshot.as_ref().is_some_and(|s| s.generation == snapshot.generation) && !self.wiki.loading {
                    self.replay_wiki_entry(target);
                    self.schedule_wiki_staleness_refresh_if_exists(req.tab);
                } else {
                    self.wiki.pending_entry = Some(target);
                    self.load_ready_wiki(req.tab, req.path, Some((head, snapshot)));
                }
                cx.notify();
                return;
            }
        }
        self.active_dialog = Some(DialogState::WikiIndexPrompt);
        cx.notify();
    }

    pub(super) fn load_ready_wiki(&mut self, tab_id: RepoTabId, path: PathBuf, ready: Option<(WikiHead, WikiSnapshot)>) {
        let repo_key = khaslana::wiki::normalize_repo_path_key(&path);
        let active = self.active_wiki_jobs.contains_key(&repo_key);
        self.wiki.invalidate_workspace_load();
        self.wiki.loading = true;
        self.wiki.error = None;
        self.wiki.loading_phase = encode(messages::LOADING_INDEX_AND_CLUSTER, &[]);
        let generation = self.wiki.load_generation;
        let storage = self.storage.clone();
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let result = wiki_task_result(|| {
                let data = storage.data_dir().ok_or_else(workspace_changed)?;
                let (head, snapshot) = match ready {
                    Some(pair) => pair,
                    None => {
                        let head = WikiHead::read(&path)?;
                        let snapshot = WikiSnapshot::existing(&data, &path, &head.oid)?;
                        (head, snapshot)
                    }
                };
                let mut result = load_existing_workspace(&path, &data, active, head, snapshot)?;
                result.project_preferences = storage.get_meta_value(&khaslana::wiki::project_tree::preferences_key(&path)).ok().flatten();
                Ok(result)
            });
            let event = match result {
                Ok(payload) => UiEvent::WikiLoaded { tab_id, repo_key, generation, payload: Box::new(payload) },
                Err(error) => UiEvent::WikiLoadFailed { tab_id, repo_key, generation, error },
            };
            send_ui_event(&tx, event);
        });
    }

    pub(crate) fn replay_wiki_entry(&mut self, target: WikiEnterTarget) {
        match target {
            WikiEnterTarget::Home | WikiEnterTarget::Return => return,
            WikiEnterTarget::Page(slug) if self.wiki.pages.iter().any(|p| p.slug == slug) => self.wiki_open_module_page(slug, true),
            WikiEnterTarget::Symbol(qn) => self.wiki_open_symbol_lens(qn, true),
            WikiEnterTarget::File(path) => self.wiki_open_file(path, true),
            WikiEnterTarget::Source { path, line, .. } => self.apply_wiki_reverse_lookup(path, line),
            WikiEnterTarget::Page(_) => {
                self.wiki.error = Some(encode(NOT_FOUND, &[]));
                self.wiki_open_module_page("overview".into(), false);
            }
        }
        self.wiki.narrow_tab = WikiNarrowTab::Doc;
    }

    pub(crate) fn open_wiki_from_file(&mut self, path: String, line: Option<u32>) {
        let Some(tab) = self.active_tab_id() else { return };
        let commit = match self.main_mode {
            MainMode::Browse => self.browse.target.as_ref().map(|t| t.commit_oid.clone()),
            MainMode::History => self.history_selected_commit.clone(),
            _ => None,
        };
        self.request_enter_wiki(tab, WikiEnterTarget::Source { path, line, commit });
    }

    pub(crate) fn open_wiki_from_browse(&mut self, path: String, line: Option<u32>) {
        self.open_wiki_from_file(path, line);
    }

    pub(crate) fn render_wiki_index_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let gate = &self.wiki_entry;
        let mut action = None;
        let mut title = CHECK;
        let mut progress_state: Option<(usize, usize)> = None;
        let body = if let Some((err, retry)) = &gate.error {
            if *retry { action = Some(RETRY); }
            resolve(err)
        } else if let (Some(head), Some(req)) = (&gate.confirm, &gate.request) {
            action = Some(ACCEPT);
            title = CREATE;
            message(DESCRIPTION, &[("path", &req.path.to_string_lossy()), ("branch", &head.branch), ("commit", head.oid.get(..12).unwrap_or(&head.oid))])
        } else if let Some((phase, done, total)) = &gate.progress {
            progress_state = Some((*done, *total));
            if *total == 0 {
                resolve(phase)
            } else {
                let pct = ((*done).min(*total) * 100) / (*total).max(1);
                format!("{}  {done}/{total} ({pct}%)", resolve(phase))
            }
        } else {
            progress_state = Some((0, 0));
            text(CHECK).to_string()
        };
        let id = gate.seq;
        self.dialog_panel(text(title), cx)
            .child(div().text_size(px(ui_theme::TYPE_BODY)).line_height(px(22.)).text_color(rgb(ui_theme::CONTENT_SECONDARY)).child(body))
            .when_some(progress_state, |panel, (done, total)| {
                let bar = if total > 0 {
                    linear_progress_bar(done, total)
                } else {
                    div().relative().h(px(4.0)).w_full().rounded(px(ui_theme::RADIUS_XS)).overflow_hidden()
                        .child(crate::bottom_progress_bar(self.progress_phase)).into_any_element()
                };
                panel.child(div().flex().flex_col().gap(px(6.0))
                    .child(bar)
                    .child(div().text_size(px(ui_theme::TYPE_META)).text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(text(PROGRESS_HINT))))
            })
            .child(dialog_actions()
                .child(settings_command_button("wiki-index-no", text(BACK), SettingsButtonTone::Secondary, true, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.wiki_entry.seq == id { this.cancel_wiki_entry(); cx.notify(); }
                    })))
                .when_some(action, |row, label| row.child(settings_command_button("wiki-index-yes", text(label), SettingsButtonTone::Primary, true, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(mut req) = this.wiki_entry.request.clone().filter(|r| r.id == id) {
                            req.approved = this.wiki_entry.confirm.take();
                            this.run_wiki_entry(req);
                            cx.notify();
                        }
                    })))))
    }
}

#[cfg(test)]
#[path = "../tests/wiki_entry.rs"]
mod tests;

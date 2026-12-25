//! 资源管理器请求可能先于启动提示到达。按顺序处理，确认前不改变仓库或会话。
use crate::repository_operations::repository_open_error;
use crate::system_integration::messages;
use crate::*;
use khaslana::git::DirectoryTarget;
use khaslana::ui_i18n::encode_with_messages;

#[derive(Default)]
pub(crate) struct DirectoryRequests {
    paths: VecDeque<PathBuf>,
    request_id: u64,
    checking: bool,
    ready: Option<Arc<DirectoryTarget>>,
    selected_format: Option<git2::ObjectFormat>,
}

#[derive(Clone, Debug)]
pub(crate) struct DirectoryChecked {
    request_id: u64,
    path: PathBuf,
    result: Result<Arc<DirectoryTarget>, String>,
}

impl DirectoryRequests {
    pub(crate) fn has_pending(&self) -> bool {
        !self.paths.is_empty()
    }

    pub(crate) fn pending_paths(&self) -> Vec<PathBuf> {
        self.paths.iter().cloned().collect()
    }

    fn enqueue(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !self.paths.contains(&path) {
                self.paths.push_back(path);
            }
        }
    }

    fn next(&mut self) {
        self.paths.pop_front();
        self.ready = None;
        self.selected_format = None;
        self.checking = false;
    }

    pub(crate) fn init_format(&self) -> git2::ObjectFormat {
        self.selected_format.unwrap_or(git2::ObjectFormat::Sha1)
    }

    pub(crate) fn select_init_format(&mut self, id: u64, format: git2::ObjectFormat) {
        if self.awaiting_confirmation(id) {
            self.selected_format = Some(format);
        }
    }

    fn begin(&mut self) -> Option<(u64, PathBuf)> {
        if self.checking {
            return None;
        }
        let path = self.paths.front()?.clone();
        self.request_id = self.request_id.wrapping_add(1);
        self.checking = true;
        Some((self.request_id, path))
    }

    fn matches(&self, id: u64, path: &Path) -> bool {
        self.request_id == id && self.paths.front().is_some_and(|front| front == path)
    }

    fn awaiting_confirmation(&self, id: u64) -> bool {
        !self.checking
            && self.request_id == id
            && matches!(self.ready.as_deref(), Some(DirectoryTarget::NeedsInit(_)))
    }
}

impl RepositoryView {
    pub(crate) fn open_external_directories(&mut self, directories: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.directory_requests.enqueue(directories);
        self.process_directory_requests(cx);
    }

    pub(crate) fn process_directory_requests(&mut self, cx: &mut Context<Self>) {
        if !self.directory_requests.has_pending()
            || self.directory_requests.checking
            || self.exit_requested
            || self.background_pointer_blocked()
            || self.active_operation_blocker_message().is_some()
        {
            return;
        }
        match self.directory_requests.ready.as_deref() {
            None => self.start_directory_check(),
            Some(DirectoryTarget::NeedsInit(target)) => {
                let path = target.path().to_path_buf();
                self.close_popups();
                self.scroll_handle("init-directory-path")
                    .set_offset(point(px(0.0), px(0.0)));
                self.active_dialog = Some(DialogState::ConfirmInitDirectory {
                    request_id: self.directory_requests.request_id,
                    path,
                });
                cx.notify();
            }
            Some(DirectoryTarget::Repository(path)) => {
                let key = normalize_repo_path(path);
                let existing = self
                    .tabs
                    .iter()
                    .find(|tab| tab.path_key().as_deref() == Some(&key));
                // activate_tab 会发起刷新，不能覆盖同一仓库正在执行的操作。
                if let Some(tab) = existing {
                    if tab.busy && self.active_tab != Some(tab.id) {
                        return;
                    }
                    self.activate_tab(tab.id);
                } else {
                    let path = path.clone();
                    self.close_popups();
                    self.open_checked_repo(path);
                }
                self.directory_requests.next();
                cx.notify();
            }
        }
    }

    fn start_directory_check(&mut self) {
        let Some((request_id, path)) = self.directory_requests.begin() else {
            return;
        };
        // 只有明确按下初始化按钮时才会带上已探测的目录身份。
        let confirmed = self.directory_requests.ready.take();
        let format = self.directory_requests.init_format();
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let message = if confirmed.is_some() {
                messages::INIT_FAILED
            } else {
                messages::OPEN_FAILED
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let result = match confirmed.as_deref() {
                    Some(DirectoryTarget::NeedsInit(target)) => {
                        GitService::init_directory_with_format(target, format)
                            .map(DirectoryTarget::Repository)
                    }
                    _ => GitService::inspect_directory(&path),
                };
                if let Ok(DirectoryTarget::Repository(root)) = &result {
                    // 标签匹配和后续加载都会用到，首次规范化也在后台完成。
                    normalize_repo_path(root);
                }
                result
            }));
            let result = match result {
                Ok(result) => result.map(Arc::new).map_err(repository_open_error),
                Err(panic) => Err(tasks::panic_message(panic)),
            }
            .map_err(|error| {
                encode_with_messages(
                    message,
                    &[("path", &path.to_string_lossy())],
                    &[("error", &error)],
                )
            });
            send_ui_event(
                &tx,
                UiEvent::DirectoryChecked(DirectoryChecked {
                    request_id,
                    path,
                    result,
                }),
            );
        });
    }

    pub(crate) fn finish_directory_check(&mut self, event: DirectoryChecked, cx: &mut Context<Self>) {
        if !self.directory_requests.checking
            || !self.directory_requests.matches(event.request_id, &event.path)
        {
            return;
        }
        self.directory_requests.checking = false;
        match event.result {
            Ok(target) => self.directory_requests.ready = Some(target),
            Err(message) => {
                self.directory_requests.next();
                self.notify_error(message, cx);
            }
        }
        self.process_directory_requests(cx);
    }

    pub(crate) fn confirm_init_directory(&mut self, id: u64) {
        if !matches!(self.active_dialog, Some(DialogState::ConfirmInitDirectory { request_id, .. }) if request_id == id)
            || !self.directory_requests.awaiting_confirmation(id)
        {
            return;
        }
        self.active_dialog = None;
        self.request_overlay_focus_restore();
        self.start_directory_check();
    }

    pub(crate) fn cancel_init_directory(&mut self, id: u64) {
        if self.directory_requests.awaiting_confirmation(id) {
            self.directory_requests.next();
        }
    }
}

#[cfg(test)]
#[path = "tests/repository_directory.rs"]
mod tests;

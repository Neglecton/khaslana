use super::*;
mod reads;
#[cfg(test)]
#[path = "../tests/remote_operations.rs"]
mod tests;
use crate::operation_ui_resources as feedback;
use khaslana::remote_workspace::RemoteExecutor;

#[derive(Clone, Copy, Debug)]
enum Slot {
    Refresh,
    Write,
    Diff,
    History,
    Files,
    HistoryDiff,
}

#[derive(Clone, Debug)]
struct Request {
    tab: RepoTabId,
    location: RemoteLocation,
    connection: u64,
    generation: u64,
    id: u64,
    slot: Slot,
}

impl Request {
    fn matches(&self, tab: &RepoTabState, connection: u64) -> bool {
        let Some(remote) = &tab.remote_workspace else {
            return false;
        };
        self.tab == tab.id
            && self.location == remote.location
            && self.connection == connection
            && self.generation == tab.repository_load_id
            && match self.slot {
                Slot::Refresh => !remote.writing && remote.request == Some(self.id),
                Slot::Write => remote.writing && remote.request == Some(self.id),
                Slot::Diff => remote.diff_id == self.id,
                Slot::History => tab.history_load_seq == self.id,
                Slot::Files => remote.files_id == self.id,
                Slot::HistoryDiff => remote.history_diff_id == self.id,
            }
    }
}

#[derive(Clone, Debug)]
enum Payload {
    Snapshot {
        data: Option<Box<RemoteSnapshot>>,
        committed: Option<String>,
        error: Option<String>,
        completed: UiMessage,
        uncertain: bool,
    },
    Diff(FileDiff),
    History(Box<UiEvent>),
}

#[derive(Clone, Debug)]
pub(crate) struct Reply {
    request: Request,
    result: Result<Payload, String>,
    disconnected: bool,
}

/// 操作已经成功后，刷新失败不能抹掉提交已落盘的事实。
fn snapshot_for(
    exec: &dyn RemoteExecutor,
    root: &str,
    target: Option<&str>,
) -> Result<RemoteSnapshot, String> {
    let mut data = git::snapshot(exec, root).map_err(error_text)?;
    if let Some(name) = target.filter(|name| data.snapshot.remotes.iter().any(|r| r.name == *name)) {
        let prefix = format!("{name}/");
        if !data
            .sync
            .as_ref()
            .and_then(|s| s.upstream.as_ref())
            .is_some_and(|s| s.starts_with(&prefix))
        {
            data.sync = git::sync_for_remote(exec, root, name).map_err(error_text)?;
        }
    }
    Ok(data)
}

fn perform_write(
    connection: &Connection,
    root: &str,
    expected: &RemoteRevision,
    action: WriteAction,
    push: Option<WriteAction>,
    target: Option<&str>,
    completed: UiMessage,
) -> Result<Payload, String> {
    let exec = connection.ssh.as_ref();
    let mut committed = None;
    let mut error = None;
    let mut uncertain = false;
    match git::write(exec, root, expected, &action) {
        Ok(()) => {
            if let WriteAction::Commit(message) = action {
                committed = Some(message);
            }
        }
        Err(err) => {
            if !exec.is_connected() {
                uncertain = true;
                error = Some(encode(messages::UNCERTAIN, &[]));
            } else {
                error = Some(error_text(err));
            }
        }
    }
    if let Some(push) = push.filter(|_| committed.is_some()) {
        let pushed = git::push_after_commit(exec, root, expected, &push);
        if let Err(err) = pushed {
            uncertain = !exec.is_connected();
            let reason = if uncertain {
                encode(messages::UNCERTAIN, &[])
            } else {
                error_text(err)
            };
            error = Some(encode_with_messages(
                messages::PUSH_FAILED,
                &[],
                &[("reason", &reason)],
            ));
        }
    }
    let data = if exec.is_connected() {
        match snapshot_for(exec, root, target) {
            Ok(snapshot) => Some(Box::new(snapshot)),
            Err(reason) => {
                error.get_or_insert_with(|| {
                    encode_with_messages(messages::RELOAD_FAILED, &[], &[("reason", &reason)])
                });
                None
            }
        }
    } else {
        None
    };
    Ok(Payload::Snapshot {
        data,
        committed,
        error,
        completed,
        uncertain,
    })
}

impl RepositoryView {
    fn request_remote<F>(&mut self, slot: Slot, run: F)
    where
        F: FnOnce(&Connection, &Request) -> Result<Payload, String> + Send + 'static,
    {
        let Some(remote) = self.remote_workspace.as_ref() else {
            return;
        };
        let location = remote.location.clone();
        // 设备任务先开始时也要挡住写入，不能排队等待它换线或删除后再执行旧命令。
        if matches!(slot, Slot::Write) && self.remote_workspaces.pending.contains_key(&location.device_id) {
            self.last_error = Some(encode(messages::BUSY, &[]));
            return;
        }
        let Some(connection) = self.remote_connection(&location.device_id).cloned() else {
            self.history_loading = HistoryLoading::default();
            self.last_error = Some(encode(messages::OFFLINE, &[]));
            return;
        };
        let id = next_request();
        let tab = self.active_tab_state_mut();
        let Some(remote) = &mut tab.remote_workspace else {
            return;
        };
        match slot {
            Slot::Refresh | Slot::Write => {
                if remote.request.is_some() {
                    return;
                }
                remote.request = Some(id);
                remote.writing = matches!(slot, Slot::Write);
                tab.repository_load_id = tab.repository_load_id.wrapping_add(1);
                tab.history_loading = HistoryLoading::default();
                tab.busy = true;
                tab.operation_kind = OperationKind::Network;
                tab.status = encode(messages::READING, &[]);
                tab.last_error = None;
            }
            Slot::Diff => remote.diff_id = id,
            Slot::History => {
                tab.history_load_seq = id;
                tab.history_loading.commits = true;
            }
            Slot::Files => {
                remote.files_id = id;
                remote.history_diff_id = 0;
                tab.history_loading.files = true;
            }
            Slot::HistoryDiff => remote.history_diff_id = id,
        }
        let request = Request {
            tab: tab.id,
            location,
            connection: connection.id,
            generation: tab.repository_load_id,
            id,
            slot,
        };
        let queue = self.remote_workspaces.queue(&request.location.device_id);
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Remote, move || {
            let _guard = queue.lock().unwrap_or_else(|p| p.into_inner());
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if connection.cancel.load(Ordering::Acquire) {
                    return Err(encode(messages::OFFLINE, &[]));
                }
                run(&connection, &request)
            }))
            .unwrap_or_else(|_| Err(encode(messages::FAILED, &[])));
            let disconnected = !connection.ssh.is_connected();
            send_remote(
                &tx,
                RemoteEvent::Repository(Reply {
                    request,
                    result,
                    disconnected,
                }),
            );
        });
    }

    pub(crate) fn refresh_remote_workspace(&mut self) {
        if self.busy {
            return;
        }
        if self.remote_workspace_offline() {
            self.reconnect_remote_workspace();
            return;
        }
        let target = self.current_remote();
        self.request_remote(Slot::Refresh, move |connection, request| {
            let exec = connection.ssh.as_ref();
            let root = &request.location.root;
            if git::open(exec, root).map_err(error_text)? != *root {
                return Err(encode(messages::WORKTREE_CHANGED, &[]));
            }
            let data = snapshot_for(exec, root, target.as_deref())?;
            Ok(Payload::Snapshot {
                data: Some(Box::new(data)),
                committed: None,
                completed: feedback::REFRESHED,
                error: None,
                uncertain: false,
            })
        });
    }

    pub(crate) fn remote_write(
        &mut self,
        action: WriteAction,
        push: Option<WriteAction>,
        completed: UiMessage,
    ) {
        let Some(remote) = self.remote_workspace.as_ref() else {
            return;
        };
        let Some(expected) = remote.revision.clone() else {
            self.last_error = Some(encode(messages::OFFLINE, &[]));
            return;
        };
        if self.busy || remote.request.is_some() {
            self.last_error = Some(encode(messages::BUSY, &[]));
            return;
        }
        if self
            .snapshot
            .as_ref()
            .is_none_or(|s| s.rebase_in_progress || s.merge_in_progress || !s.conflicts.is_empty())
        {
            self.last_error = Some(encode(messages::CONFLICT_HELP, &[]));
            return;
        }
        let target = self.current_remote();
        let label = self.remote_workspace_label().unwrap_or_default();
        self.request_remote(Slot::Write, move |connection, request| {
            perform_write(
                connection,
                &request.location.root,
                &expected,
                action,
                push,
                target.as_deref(),
                completed,
            )
        });
        if self.remote_workspace.as_ref().is_some_and(|r| r.writing) {
            self.status = encode(messages::WRITING, &[("target", &label)]);
        }
    }

    pub(crate) fn remote_commit(&mut self, push: bool) {
        let message = self.commit_message.value.trim().to_owned();
        if message.is_empty() {
            self.last_error = Some(error_text(khaslana::GitError::EmptyCommitMessage));
            return;
        }
        if self.change_paths(DiffScope::Staged).is_empty() {
            self.last_error = Some(error_text(khaslana::GitError::EmptyCommit));
            return;
        }
        let mut next = None;
        let completed = if push {
            let Some(snapshot) = self.snapshot.as_ref() else {
                return;
            };
            let defaults = match remote_branch_dialog_defaults(snapshot, self.current_remote()) {
                Ok(values) => values,
                Err(error) => {
                    self.last_error = Some(error);
                    return;
                }
            };
            next = Some(WriteAction::Push {
                remote: defaults.remote,
                local: defaults.local_branch,
                branch: defaults.remote_branch,
            });
            feedback::COMMITTED_PUSHED
        } else {
            feedback::COMMITTED
        };
        self.remote_write(WriteAction::Commit(message), next, completed);
    }

    pub(super) fn apply_remote_snapshot(&mut self, data: RemoteSnapshot, cx: &mut Context<Self>) {
        let Some(remote) = &mut self.remote_workspace else {
            return;
        };
        let uncertain = std::mem::take(&mut remote.uncertain);
        let pending_diff = remote.pending_diff.take();
        remote.revision = Some(data.revision);
        remote.request = None;
        remote.writing = false;
        self.repository_load_id = self.repository_load_id.wrapping_add(1);
        self.busy = false;
        self.operation_kind = OperationKind::Local;
        self.loading = RepositoryLoading::default();
        self.sync_selected_remote(&data.snapshot);
        self.branch_sync_status = data.sync;
        self.change_indexes = ChangeListIndexes::rebuild(&data.snapshot.changes);
        self.snapshot = Some(data.snapshot);
        self.prune_change_selection();
        self.scroll_local_branch_to_current();
        self.diff_line_selection.clear();
        self.diff_line_selection_anchor = None;
        if let Some((path, scope)) = pending_diff
            && self.snapshot.as_ref().is_some_and(|s| diff_scope_still_present(&s.changes, &path, &scope))
        {
            self.load_diff(path, scope);
        } else {
            self.refresh_diff_after_stage_change();
        }
        self.refresh_history();
        self.reload_history_if_active();
        self.last_error = None;
        self.status = encode(feedback::REFRESHED, &[]);
        if uncertain {
            self.notify_warning(encode(messages::CHECK_RESULT, &[]), cx);
        }
    }

    pub(super) fn finish_remote_operation(&mut self, reply: Reply, cx: &mut Context<Self>) {
        let request = reply.request;
        let id = &request.location.device_id;
        let Some(connection) = self.remote_workspaces.connections.get(id) else {
            return;
        };
        if !self
            .tab(request.tab)
            .is_some_and(|tab| request.matches(tab, connection.id))
        {
            // 文件或标签已切换时丢弃内容，但断线仍影响共用同一连接的其他标签。
            if reply.disconnected && connection.id == request.connection {
                self.disconnect_device(id);
            }
            return;
        }
        if matches!(request.slot, Slot::Diff | Slot::HistoryDiff)
            && let Err(reason) = &reply.result
            && !reply.disconnected
            && crate::diff_view::is_full_file_too_large_error(reason)
            && self.tab(request.tab).is_some_and(|tab| tab.full_file_view)
        {
            self.with_tab_context(request.tab, |this| {
                this.last_error = Some(reason.clone());
                this.revert_full_file_if_too_large_error();
            });
            return;
        }
        if matches!(request.slot, Slot::Write | Slot::Refresh) && self.active_tab_id() == Some(request.tab) {
            self.remote_branch_operation.refreshing = false;
        }
        let mut error = None;
        let mut done = None;
        if matches!(request.slot, Slot::Diff)
            && let Some(remote) = self.tab_mut(request.tab).and_then(|tab| tab.remote_workspace.as_mut()) {
            remote.pending_diff = None;
        }
        match reply.result {
            Ok(Payload::History(event)) => self.handle_ui_event(*event, cx),
            Ok(Payload::Diff(diff)) => {
                self.with_tab_context(request.tab, |this| {
                    this.diff = Some(Arc::new(diff));
                    this.diff_headers_expanded = false;
                    this.diff_syntax = None;
                    this.schedule_syntax_highlight(SyntaxSlot::WorktreeDiff);
                    this.status = encode(feedback::DIFF_LOADED, &[]);
                });
            }
            Ok(Payload::Snapshot {
                data,
                committed,
                error: failure,
                completed,
                uncertain,
            }) => {
                self.with_tab_context(request.tab, |this| {
                    if let Some(message) = committed
                        && this.commit_message.value.trim() == message
                    {
                        this.commit_message.clear();
                        this.scroll_handle("commit-message-input-scroll")
                            .set_offset(point(px(0.0), px(0.0)));
                    }
                    if let Some(data) = data {
                        this.apply_remote_snapshot(*data, cx);
                    } else {
                        this.invalidate_remote_snapshot(uncertain);
                    }
                    if failure.is_none() {
                        this.status = encode(completed, &[]);
                        if matches!(request.slot, Slot::Write) {
                            done = Some(this.status.clone());
                        }
                    }
                });
                error = failure;
            }
            Err(reason) => {
                self.with_tab_context(request.tab, |this| match request.slot {
                    Slot::Write | Slot::Refresh => {
                        this.invalidate_remote_snapshot(matches!(request.slot, Slot::Write))
                    }
                    Slot::History => this.history_loading.commits = false,
                    Slot::Files => this.history_loading.files = false,
                    Slot::HistoryDiff => this.history_loading.diff = false,
                    Slot::Diff => {}
                });
                error = Some(if matches!(request.slot, Slot::Write) {
                    encode(messages::UNCERTAIN, &[])
                } else {
                    reason
                });
            }
        }
        if reply.disconnected {
            self.disconnect_device(id);
        }
        if let Some(error) = error {
            if let Some(tab) = self.tab_mut(request.tab) {
                tab.last_error = Some(error.clone());
            }
            self.notify_error(error, cx);
        } else if let Some(message) = done {
            self.notify_completion(&message, cx);
        }
    }

    fn invalidate_remote_snapshot(&mut self, uncertain: bool) {
        if let Some(remote) = &mut self.remote_workspace {
            remote.uncertain |= uncertain;
            remote.writing = false;
            remote.request = None;
            remote.revision = None;
        }
        self.busy = false;
        self.operation_kind = OperationKind::Local;
        self.history_loading = HistoryLoading::default();
        self.status = encode(messages::OFFLINE, &[]);
    }
}

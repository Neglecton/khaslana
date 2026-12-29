use super::*;

impl RepositoryView {
    pub(crate) fn load_remote_diff(&mut self, path: String, scope: DiffScope) {
        let encoding = self.current_diff_encoding_choice();
        let full = self.full_file_view;
        let ignore = self.ignore_whitespace;
        if let Some(remote) = &mut self.remote_workspace {
            remote.pending_diff = Some((path.clone(), scope.clone()));
        }
        self.diff = None;
        self.diff_syntax = None;
        self.last_error = None;
        self.status = encode(messages::READING, &[]);
        self.request_remote(Slot::Diff, move |connection, request| {
            git::diff(
                connection.ssh.as_ref(),
                &request.location.root,
                &path,
                scope,
                full,
                ignore,
                encoding,
            )
            .map(Payload::Diff)
            .map_err(error_text)
        });
    }

    pub(crate) fn load_remote_history(&mut self, append: bool) {
        if self.history_loading.commits || !self.workspace_ready() {
            return;
        }
        let scope = self.history_scope;
        let path_filter = self.history_file_filter.clone();
        let previous = append
            .then(|| self.history_commits.last().map(|c| c.oid.clone()))
            .flatten();
        let start = if previous.is_some() {
            self.history_commits.len() - 1
        } else {
            0
        };
        self.request_remote(Slot::History, move |connection, request| {
            // 翻页重读上一页的尾项。远端引用若已移动，重新取首页，避免漏行或重复。
            let read = |start, count| {
                git::history(
                    connection.ssh.as_ref(),
                    &request.location.root,
                    scope,
                    path_filter.as_deref(),
                    start,
                    count,
                )
                .map_err(error_text)
            };
            let mut commits = read(start, HISTORY_PAGE_SIZE + 1 + usize::from(previous.is_some()))?;
            let mut append = false;
            if let Some(last) = previous {
                if commits.first().is_some_and(|c| c.oid == last) {
                    commits.remove(0);
                    append = true;
                } else {
                    commits = read(0, HISTORY_PAGE_SIZE + 1)?;
                }
            }
            let has_more = commits.len() > HISTORY_PAGE_SIZE;
            commits.truncate(HISTORY_PAGE_SIZE);
            Ok(Payload::History(Box::new(UiEvent::HistoryCommitsLoaded {
                tab_id: request.tab,
                load_id: request.generation,
                seq: request.id,
                scope,
                path_filter,
                commits,
                refs_cache: None,
                has_more,
                append,
            })))
        });
    }

    pub(crate) fn load_remote_commit_files(&mut self, oid: String) {
        self.request_remote(Slot::Files, move |connection, request| {
            let files = git::commit_files(connection.ssh.as_ref(), &request.location.root, &oid)
                .map_err(error_text)?;
            Ok(Payload::History(Box::new(UiEvent::HistoryFilesLoaded {
                tab_id: request.tab,
                load_id: request.generation,
                commit_oid: oid,
                files,
            })))
        });
    }

    pub(crate) fn load_remote_commit_diff(&mut self, commit_oid: String, path: String) {
        let encoding = self.current_diff_encoding_choice();
        let full = self.full_file_view;
        let ignore = self.ignore_whitespace;
        self.request_remote(Slot::HistoryDiff, move |connection, request| {
            let diff = git::commit_diff(
                connection.ssh.as_ref(),
                &request.location.root,
                &commit_oid,
                &path,
                full,
                ignore,
                encoding,
            )
            .map_err(error_text)?;
            Ok(Payload::History(Box::new(UiEvent::HistoryDiffLoaded {
                tab_id: request.tab,
                load_id: request.generation,
                commit_oid,
                path,
                diff,
            })))
        });
    }
}

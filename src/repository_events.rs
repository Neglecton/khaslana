//! RepositoryView 的 UI 事件归约与状态落位。

use crate::*;
#[path = "event_ui_resources.rs"]
mod messages;
use khaslana::ui_i18n::{encode, text};

impl RepositoryView {
    pub(crate) fn handle_ui_event(&mut self, event: UiEvent, cx: &mut Context<Self>) {
        match event {
            #[cfg(windows)]
            UiEvent::ExternalLaunch { directories } => {
                self.show_main_window();
                self.open_external_directories(directories, cx);
            }
            #[cfg(windows)]
            UiEvent::DirectoryChecked(event) => self.finish_directory_check(event, cx),
            #[cfg(windows)]
            UiEvent::ExplorerMenuUpdated(result) => self.finish_explorer_menu(result, cx),
            UiEvent::Recovery(event) => self.handle_recovery_event(event, cx),
            UiEvent::ConflictDraftApplied { tab_id, session_id, path, draft, snapshot, resolve } => {
                self.with_tab_context(tab_id, |this| {
                    if !resolve && this.conflict_workbench.session_id == session_id
                        && let Some(view) = this.conflict_workbench.files.get_mut(&path)
                        && view.draft == draft {
                        view.mark_applied();
                    }
                });
                self.handle_ui_event(UiEvent::OperationFinished {
                    tab_id: Some(tab_id),
                    message: if resolve { encode(messages::CONFLICT_APPLIED_RESOLVED, &[]) } else { encode(messages::CONFLICT_DRAFT_APPLIED, &[]) }.into(),
                    snapshot: Some(snapshot), diff: None,
                }, cx);
            }
            UiEvent::ConflictFilesLoaded { tab_id, session_id, generation, results } => {
                self.with_tab_context(tab_id, |this| {
                    if this.conflict_workbench.session_id != session_id || this.conflict_workbench.load_generation != generation {
                        return;
                    }
                    this.conflict_workbench.loading = false;
                    for (path, result) in results {
                        if !this.snapshot.as_ref().is_some_and(|s| s.conflicts.contains(&path)) { continue }
                        match result {
                            Ok(view) => { this.conflict_workbench.files.entry(path).or_insert(view); }
                            Err(error) => { this.conflict_workbench.load_errors.insert(path, error); }
                        }
                    }
                    this.sync_conflict_editor_from_state();
                    this.schedule_conflict_syntax_for_selected(&[
                        ConflictSyntaxPane::Ours, ConflictSyntaxPane::Theirs, ConflictSyntaxPane::Draft,
                    ]);
                    this.maybe_auto_open_external_merge_for_selected_conflict();
                });
            }
            UiEvent::SshUi(event) => self.handle_ssh_ui_event(event, cx),
            UiEvent::RemoteWorkspace(event) => self.handle_remote_event(*event, cx),
            UiEvent::GitConfigLoaded { request_id, result } => {
                self.handle_git_config_loaded(request_id, result, cx);
            }
            UiEvent::GitConfigSaved { request_id, result } => {
                self.handle_git_config_saved(request_id, result, cx);
            }
            UiEvent::UiTick => {
                self.tick_ssh_host_challenges(cx);
                self.resume_device_reply(cx);
                self.tick_recovery(cx);
                self.progress_phase = self.progress_phase.wrapping_add(1);
                let now = Instant::now();
                let feedbacks_before = self.feedbacks.len();
                self.feedbacks.retain(|feedback| !feedback.is_expired(now));
                let feedbacks_expired = self.feedbacks.len() != feedbacks_before;
                self.handle_tray_action(cx);
                #[cfg(windows)]
                self.process_directory_requests(cx);
                // 周期静默更新检查（12 小时一次）：到期才触发；fire 时读取
                // auto_check 开关（会话中切换设置即时生效）；重排下次时刻
                // 无条件执行，开关关闭也不堆积错过的检查。
                if now >= self.next_periodic_update_check {
                    self.next_periodic_update_check = now + PERIODIC_UPDATE_CHECK_INTERVAL;
                    if self.update_preferences.auto_check {
                        self.start_update_check(UpdateCheckTrigger::Periodic);
                    }
                }
                // 空闲期不做全窗口重绘（UiTick 每 420ms 一次，无条件 notify 会让
                // 应用常驻 2.4Hz 重绘并触发渲染路径里的重复计算）：只在时态内容
                // 变化时通知——底部进度线在动画（有加载中操作）、操作遮罩到延迟
                // 阈值需要显示、或有过期反馈被移除。托盘动作无需重绘。
                if self.has_active_loading()
                    || self.active_operation_blocker_message().is_some()
                    || feedbacks_expired
                {
                    cx.notify();
                }
                // 任务栏进度兜底节拍：覆盖不经事件批的直接状态变化（最小化时
                // 渲染暂停，render 路径的 drain 不跑）。控制器去重，开销仅字段读。
                self.sync_taskbar_progress();
                // UiTick 不走事件末尾的统一 notify。
                return;
            }
            UiEvent::OperationStarted { tab_id, message } => {
                self.apply_status_event(tab_id, |this| {
                    this.busy = true;
                    this.operation_kind = OperationKind::from_message(&message);
                    this.status = message;
                    this.last_error = None;
                });
            }
            UiEvent::OperationProgress { tab_id, message } => {
                self.apply_status_event(tab_id, |this| {
                    this.status = message;
                });
            }
            UiEvent::CloneProgress { task_id, message, done, total } => {
                self.handle_clone_progress(task_id, message, done, total);
            }
            UiEvent::CloneFinished { task_id, snapshot } => {
                self.handle_clone_finished(task_id, snapshot, cx);
            }
            UiEvent::CloneFailed { task_id, error, cancelled } => {
                self.handle_clone_failed(task_id, error, cancelled, cx);
            }
            UiEvent::RepositoryFastLoaded {
                tab_id,
                message,
                snapshot,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        let was_merge_in_progress = this.merge_in_progress();
                        let merge_in_progress = snapshot.merge_in_progress;
                        let merge_message = snapshot.merge_message.clone();
                        this.busy = false;
                        this.operation_blocker = OperationBlocker::None;
                        this.operation_blocker_started = None;
                        this.loading = RepositoryLoading {
                            metadata: true,
                            status_fast: true,
                            status_full: true,
                        };
                        this.status = message;
                        this.last_error = None;
                        this.diff = None;
                        this.branch_sync_status = None;
                        this.branch_sync_loading = false;
                        this.refresh_history();
                        this.change_selection.clear();
                        this.repo_path = Some(snapshot.path.clone());
                        this.sync_selected_remote(&snapshot);
                        this.change_indexes = ChangeListIndexes::rebuild(&snapshot.changes);
                        this.snapshot = Some(snapshot);
                        this.sync_merge_message_transition(
                            was_merge_in_progress,
                            merge_in_progress,
                            merge_message,
                        );
                        this.sync_conflict_mode_with_snapshot();
                        this.scroll_local_branch_to_current();
                        // 仓库（重）加载后历史引用已变：已有历史列表时不受视图限制地后台刷新，
                        // 覆盖切换分支/拉取/推送等引用类操作；初始打开（列表为空）不预加载。
                        this.reload_history_after_change();
                        // 已启用索引的仓库：后台增量检查（mtime+size 无变化时零写入）。
                        let loaded_path = this.repo_path.clone();
                        this.maybe_auto_code_index_refresh(loaded_path.as_deref(), cx);
                    }
                });
            }
            UiEvent::RepositoryMetadataLoaded {
                tab_id,
                message,
                snapshot,
                load_id,
            } => {
                let mut sync_request = None;
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        this.busy = false;
                        this.operation_blocker = OperationBlocker::None;
                        this.operation_blocker_started = None;
                        this.loading.metadata = false;
                        this.status = message;
                        this.merge_metadata_snapshot(snapshot);
                        this.scroll_local_branch_to_current();
                        sync_request = this.prepare_branch_sync_status_request();
                    }
                });
                if let Some((tab_id, path, remote, load_id, request_id)) = sync_request {
                    self.load_branch_sync_status_for_tab(tab_id, path, remote, load_id, request_id);
                }
                self.finish_pending_search_branch(tab_id, load_id, cx);
            }
            UiEvent::RepositoryStatusFastLoaded {
                tab_id,
                message,
                changes,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        this.loading.status_fast = false;
                        this.status = message;
                        this.replace_changes(changes);
                    }
                });
            }
            UiEvent::RepositoryStatusFullLoaded {
                tab_id,
                message,
                changes,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        this.loading.status_full = false;
                        this.status = message;
                        this.replace_changes(changes);
                    }
                });
            }
            UiEvent::RepositoryLoadStageFailed {
                tab_id,
                error,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        // 快照到达前仍处于忙碌状态，保留快速打开失败的通知，旧请求不得弹出。
                        if this.busy {
                            this.notify_error(error.clone(), cx);
                        }
                        this.loading = RepositoryLoading::default();
                        this.operation_kind = OperationKind::Local;
                        this.status = encode(messages::LOAD_FAILED, &[]).to_string();
                        this.last_error = Some(error);
                    }
                });
            }
            UiEvent::RepositoryLoadFinished { tab_id, load_id } => {
                self.active_repository_loads = self.active_repository_loads.saturating_sub(1);
                if self
                    .tab(tab_id)
                    .is_some_and(|tab| tab.repository_load_id == load_id)
                {
                    self.apply_status_event(Some(tab_id), |this| {
                        // 元数据失败或 panic 后，未完成的搜索定位不能遗留到后续重载。
                        if this.pending_search_branch.as_ref().is_some_and(|pending| pending.load_id == load_id) {
                            this.pending_search_branch = None;
                        }
                        this.busy = false;
                        this.operation_blocker = OperationBlocker::None;
                        this.operation_blocker_started = None;
                        this.operation_kind = OperationKind::Local;
                    });
                    // 仅当本仓库已存在 wiki.db 时异步刷新过期标脏状态，无 Wiki 的仓库零开销。
                    self.schedule_wiki_staleness_refresh_if_exists(tab_id);
                }
                self.start_queued_repository_loads();
            }
            UiEvent::OperationFinished {
                tab_id,
                message,
                snapshot,
                diff,
            } => {
                let toast_message = message.clone();
                let keeps_remote_branch_dialog = matches!(
                    self.active_dialog.as_ref(),
                    Some(DialogState::RemoteBranchOperation { .. })
                );
                let should_refresh_repository =
                    operation_requires_repository_refresh(&message) && !keeps_remote_branch_dialog;
                let affects_commit_history = operation_affects_commit_history(&message);
                let should_refresh_submodules = operation_refreshes_submodule_dialog(&message)
                    && self.active_dialog == Some(DialogState::SubmoduleManager);
                let has_snapshot = snapshot.is_some();
                let has_diff = diff.is_some();
                let mut full_status_request = None;
                let mut sync_request = None;
                let mut repository_refresh_request = None;
                self.apply_status_event(tab_id, |this| {
                    this.busy = false;
                    this.operation_blocker = OperationBlocker::None;
                    this.operation_blocker_started = None;
                    this.remote_branch_operation.refreshing = false;
                    this.operation_kind = OperationKind::Local;
                    this.loading = RepositoryLoading::default();
                    this.status = message;
                    if let Some(snapshot) = snapshot {
                        let was_merge_in_progress = this.merge_in_progress();
                        let merge_in_progress = snapshot.merge_in_progress;
                        let merge_message = snapshot.merge_message.clone();
                        this.repo_path = (!snapshot.path.as_os_str().is_empty())
                            .then(|| snapshot.path.clone())
                            .or_else(|| this.repo_path.clone());
                        this.sync_selected_remote(&snapshot);
                        this.change_indexes = ChangeListIndexes::rebuild(&snapshot.changes);
                        if !snapshot.conflicts.is_empty() {
                            this.diff = None;
                            this.diff_headers_expanded = false;
                            this.reset_uniform_scroll("diff-scroll");
                        }
                        this.snapshot = Some(snapshot);
                        this.sync_merge_message_transition(
                            was_merge_in_progress,
                            merge_in_progress,
                            merge_message,
                        );
                        this.prune_stash_preview();
                        this.prune_change_selection();
                        this.sync_conflict_mode_with_snapshot();
                        this.refresh_history();
                        this.scroll_local_branch_to_current();
                        if affects_commit_history {
                            // 创建/移动提交或 HEAD 的操作：无论当前视图都后台刷新
                            // 提交记录及其 HEAD/分支/标签徽章，不再需要人工刷新。
                            this.reload_history_after_change();
                        } else {
                            this.reload_history_if_active();
                        }
                        if let Some(tab_id) = tab_id {
                            if should_refresh_repository {
                                repository_refresh_request =
                                    this.repo_path.clone().map(|path| (tab_id, path));
                            } else {
                                full_status_request = this
                                    .repo_path
                                    .clone()
                                    .map(|path| (tab_id, path, this.repository_load_id));
                                this.loading.status_full = true;
                            }
                        }
                        if !should_refresh_repository {
                            sync_request = this.prepare_branch_sync_status_request();
                        }
                    }
                    if let Some(diff) = diff {
                        let diff = Arc::new(diff);
                        if let Some(repo_path) = this.repo_path.as_deref() {
                            let cache_key = this.diff_cache_key(
                                DiffCacheKind::Worktree {
                                    scope: diff.scope.clone(),
                                    path: diff.path.clone(),
                                },
                                repo_path,
                            );
                            this.cache_diff(cache_key, diff.clone());
                        }
                        this.diff = Some(diff);
                        this.diff_headers_expanded = false;
                        this.diff_syntax = None;
                        this.schedule_syntax_highlight(SyntaxSlot::WorktreeDiff);
                        this.reset_uniform_scroll("diff-scroll");
                    }
                });
                // 暂存/取消暂存（整文件或按块/按行）后差异面板跟随刷新。
                // 必须先于全量状态补全/分支同步请求执行：load_diff 会经
                // spawn_operation 递增 repository_load_id（diff 缓存失效机制），
                // 这些后台请求若沿用闭包内捕获的旧代际，结果到达时会因代际
                // 守卫不匹配被丢弃，变更列表将停留在不含未跟踪文件的操作快照上。
                if operation_refreshes_worktree_diff(&toast_message) {
                    self.refresh_diff_after_stage_change();
                    let op_repo = tab_id
                        .and_then(|id| self.tabs.iter().find(|tab| tab.id == id))
                        .and_then(|tab| tab.repo_path.clone());
                    self.maybe_auto_code_index_refresh(op_repo.as_deref(), cx);
                }
                if affects_commit_history
                    && let Some(tid) = tab_id
                {
                    self.schedule_wiki_staleness_refresh_if_exists(tid);
                }
                if let Some((tab_id, path, _)) = full_status_request {
                    // 代际需在差异重载之后取最新值（见上），否则结果会被守卫丢弃。
                    if let Some(load_id) = self.tab(tab_id).map(|tab| tab.repository_load_id) {
                        self.load_full_status_for_tab(
                            tab_id,
                            path,
                            load_id,
                            encode(messages::STATUS_COMPLETED, &[]).to_string(),
                        );
                    }
                }
                if let Some((tab_id, path, remote, _, request_id)) = sync_request {
                    if let Some(load_id) = self.tab(tab_id).map(|tab| tab.repository_load_id) {
                        self.load_branch_sync_status_for_tab(
                            tab_id, path, remote, load_id, request_id,
                        );
                    }
                }
                if let Some((tab_id, path)) = repository_refresh_request {
                    // 分支引用变化后重新走完整仓库加载，避免只应用操作快照时遗漏引用或状态更新。
                    self.queue_repository_load(
                        tab_id,
                        path,
                        messages::REFRESH_BRANCH_STARTED,
                        messages::REFRESH_BRANCH_COMPLETED,
                        LoadPriority::Background,
                    );
                }
                if should_notify_operation_finished(&toast_message, has_snapshot, has_diff) {
                    self.notify_completion(&toast_message, cx);
                }
                if should_refresh_submodules {
                    self.load_submodules();
                }
            }
            UiEvent::DiscardChangeFinished {
                tab_id,
                message,
                snapshot,
                changes,
                load_id,
            } => {
                let toast_message = message.clone();
                let mut should_notify = false;
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        should_notify = true;
                        this.busy = false;
                        this.operation_blocker = OperationBlocker::None;
                        this.operation_blocker_started = None;
                        this.operation_kind = OperationKind::Local;
                        this.loading = RepositoryLoading::default();
                        this.status = message;
                        this.last_error = None;
                        this.repo_path = Some(snapshot.path.clone());
                        this.sync_selected_remote(&snapshot);
                        this.change_indexes = ChangeListIndexes::rebuild(&snapshot.changes);
                        this.snapshot = Some(snapshot);
                        this.prune_stash_preview();
                        this.sync_conflict_mode_with_snapshot();
                        this.replace_changes(changes);
                        this.diff = None;
                        this.diff_headers_expanded = false;
                        this.reset_uniform_scroll("diff-scroll");
                        this.refresh_history();
                        this.scroll_local_branch_to_current();
                        this.reload_history_if_active();
                    }
                });
                if should_notify {
                    self.notify_success(toast_message, cx);
                }
            }
            UiEvent::CredentialRecordsLoaded { records, message } => {
                let toast_message = message.clone();
                self.end_global_test_busy();
                self.operation_blocker = OperationBlocker::None;
                self.operation_blocker_started = None;
                self.credential_records = records;
                self.status = message;
                self.last_error = None;
                if Self::should_toast_completion(&toast_message) {
                    self.notify_completion(&toast_message, cx);
                }
            }
            UiEvent::SshCredentialsDiscovered { request_id, result } => {
                if request_id == self.ssh_credential_discovery.request_id {
                    let key_count = result.keys.len();
                    let agent_count = result.agent_identities.len();
                    self.ssh_credential_discovery.loading = false;
                    self.ssh_credential_discovery.result = Some(result);
                    self.ssh_credential_discovery.error = None;
                    self.status =
                        encode(messages::SSH_DISCOVERED, &[("keys", &key_count.to_string()), ("agents", &agent_count.to_string())]);
                }
            }
            UiEvent::SshCredentialDiscoveryFailed { request_id, error } => {
                if request_id == self.ssh_credential_discovery.request_id {
                    self.ssh_credential_discovery.loading = false;
                    self.ssh_credential_discovery.error = Some(error.clone());
                    self.status = encode(messages::SSH_FAILED, &[]).into();
                    self.last_error = Some(error);
                }
            }
            UiEvent::OAuthLoginReady {
                request_id,
                provider,
                url,
                user_code,
            } => {
                if request_id == self.oauth_login_flow.request_id {
                    self.oauth_login_flow.user_code = user_code;
                    self.oauth_login_flow.verification_uri = Some(url.clone());
                    open_url(&url);
                    self.status = encode(messages::LOGIN_BROWSER, &[("provider", provider.label())]);
                }
            }
            UiEvent::OAuthLoginSucceeded {
                request_id,
                provider,
                username,
                token,
                gitee_refresh,
            } => {
                if request_id == self.oauth_login_flow.request_id {
                    let (host_url, note) = match provider {
                        OAuthProvider::Github => ("github.com", encode(messages::GITHUB_SUCCESS, &[])),
                        OAuthProvider::Gitee => (
                            "gitee.com",
                            if gitee_refresh.is_some() {
                                encode(messages::GITEE_SUCCESS, &[])
                            } else {
                                // 旧版 broker 未透传 refresh_token：保持手动续期提示。
                                encode(messages::GITEE_EXPIRING, &[])
                            },
                        ),
                    };
                    let provider_label = provider.label();
                    self.oauth_login_flow.loading = false;
                    self.oauth_login_flow.provider = None;
                    self.oauth_login_flow.user_code = None;
                    self.oauth_login_flow.verification_uri = None;
                    self.oauth_login_flow.cancel = None;
                    // 把令牌当作 PAT 填入 HTTPS 凭据表单并直接保存，用户无需手动录入。
                    self.credential_form_mode = CredentialFormMode::Https;
                    self.credential_username.set_value(username.clone());
                    self.credential_secret.set_value(token);
                    if self.credential_display_name.value.trim().is_empty()
                        || !self.credential_display_name.value.contains(provider_label)
                    {
                        self.credential_display_name
                            .set_value(format!("{provider_label} · {username}"));
                    }
                    if !self
                        .credential_remote_url
                        .value
                        .to_ascii_lowercase()
                        .contains(host_url)
                    {
                        self.credential_remote_url
                            .set_value(format!("https://{host_url}"));
                    }
                    self.credential_scope = CredentialScope::Host;
                    self.save_credential_form();
                    // Gitee：把自动续期材料落到独立 Keyring 条目（绑定刚保存的记录）。
                    if let (OAuthProvider::Gitee, Some(record_id)) =
                        (provider, self.pending_gitee_refresh_record.take())
                        && let Some((refresh_token, expires_at)) = gitee_refresh
                    {
                        if let Err(err) = khaslana::credentials::save_gitee_refresh_payload(
                            &record_id,
                            &refresh_token,
                            expires_at,
                        ) {
                            tracing::warn!("Gitee 续期材料保存失败：{err}");
                            self.notify_warning(
                                encode(messages::GITEE_RENEWAL_FAILED, &[]),
                                cx,
                            );
                        }
                    } else {
                        self.pending_gitee_refresh_record = None;
                    }
                    self.notify_success(note, cx);
                }
            }
            UiEvent::GiteeTokenRefreshed { success, message } => {
                if success {
                    self.status = message;
                } else {
                    // 续期失败不阻断当前操作（旧令牌继续尝试），提示重新登录即可恢复。
                    self.notify_warning(message, cx);
                }
            }
            UiEvent::OAuthLoginFailed { request_id, error } => {
                if request_id == self.oauth_login_flow.request_id {
                    let label = self
                        .oauth_login_flow
                        .provider
                        .map(|p| p.label())
                        .unwrap_or("OAuth");
                    self.oauth_login_flow.loading = false;
                    self.oauth_login_flow.provider = None;
                    self.oauth_login_flow.user_code = None;
                    self.oauth_login_flow.verification_uri = None;
                    self.oauth_login_flow.cancel = None;
                    self.oauth_login_flow.error = Some(error.clone());
                    self.last_error = Some(error.clone());
                    self.notify_error(khaslana::ui_i18n::encode_with_messages(messages::LOGIN_FAILED, &[("provider", label)], &[("error", &error)]), cx);
                }
            }
            UiEvent::CredentialSshKeyFileSelected { path } => {
                if let Some(path) = path {
                    self.use_discovered_ssh_key(path);
                } else {
                    self.status = encode(messages::SSH_CANCELLED, &[]).into();
                }
            }
            UiEvent::HistoryCommitsLoaded {
                tab_id,
                commits,
                refs_cache,
                append,
                has_more,
                scope,
                path_filter,
                load_id,
                seq,
            } => {
                self.with_tab_context(tab_id, |this| {
                    // 仅最新一代请求（seq 匹配）复位加载标志并应用数据；
                    // 旧一代晚到的结果直接丢弃，避免覆盖新数据。
                    // seq 匹配但 load_id 失配（操作作废了本次请求）也要复位标志，
                    // 否则 history_loading.commits 永久为 true 会吞掉后续所有历史加载。
                    if seq == this.history_load_seq {
                        this.history_loading.commits = false;
                        if this.history_commits_event_matches(
                            load_id,
                            scope,
                            path_filter.as_deref(),
                        ) {
                            this.history_refs_cache = refs_cache;
                            this.history_has_more = has_more;
                            if append {
                                this.history_commits.extend(commits);
                            } else {
                                this.history_commits = commits;
                                let was_refreshing = this.history_refreshing;
                                if was_refreshing {
                                    // 刷新时保留选中提交（若仍存在于新列表）。
                                    // 选中的文件列表与差异按 oid 不可变，一并保留，
                                    // 避免出现“详情显示选中提交、文件/差异永远空占位”
                                    // 的不一致（历史上这里的清空没有配套重载）。
                                    let still_exists =
                                        this.history_selected_commit.as_ref().is_some_and(|oid| {
                                            this.history_commits
                                                .iter()
                                                .any(|c| c.oid == oid.as_str())
                                        });
                                    if !still_exists {
                                        this.history_selected_commit = None;
                                        this.history_files.clear();
                                        this.history_selected_file = None;
                                        this.history_diff = None;
                                    }
                                } else {
                                    // 非刷新（scope 切换/初始加载）：全部重置
                                    this.history_selected_commit = None;
                                    this.history_files.clear();
                                    this.history_selected_file = None;
                                    this.history_diff = None;
                                }
                                this.history_refreshing = false;
                            }
                            // 过滤模式下隐藏提交图形列：过滤后中间提交缺失，
                            // 泳道线会断裂，跳过泳道计算并让行渲染不画图形。
                            this.history_graph_rows = if this.history_file_filter.is_none() {
                                commit_graph_view::commit_graph_rows(&this.history_commits)
                            } else {
                                Vec::new()
                            };

                            if this.history_selected_commit.is_none() {
                                if let Some(commit) = this.history_commits.first() {
                                    this.select_history_commit(commit.oid.clone());
                                } else {
                                    this.status = encode(messages::HISTORY_EMPTY, &[]).to_string();
                                }
                            } else {
                                this.status = encode(messages::HISTORY_LOADED, &[]).to_string();
                                // 自愈：选中保留但文件列表为空（旧状态冻结、或此前的
                                // 文件加载被仓库重载作废）时重新拉取；非空时
                                // select_history_commit 幂等跳过，不影响现有展示。
                                if let Some(oid) = this.history_selected_commit.clone() {
                                    this.select_history_commit(oid);
                                }
                            }
                        }
                    }
                });
            }
            UiEvent::HistoryFilesLoaded {
                tab_id,
                commit_oid,
                files,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.history_selected_commit.as_deref() == Some(commit_oid.as_str())
                    {
                        this.history_loading.files = false;
                        this.history_files = files;
                        this.history_selected_file = None;
                        this.history_diff = None;
                        this.history_diff_headers_expanded = false;

                        if let Some(preferred) = preferred_history_file(
                            this.history_file_filter.as_deref(),
                            &this.history_files,
                        ) {
                            this.select_history_file(preferred);
                        } else {
                            this.status = encode(messages::COMMIT_FILES_EMPTY, &[]).to_string();
                        }
                    }
                });
            }
            UiEvent::HistoryDiffLoaded {
                tab_id,
                commit_oid,
                path,
                diff,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.history_selected_commit.as_deref() == Some(commit_oid.as_str())
                        && this.history_selected_file.as_deref() == Some(path.as_str())
                    {
                        this.history_loading.diff = false;
                        let diff = Arc::new(diff);
                        if let Some(repo_path) = this.repo_path.as_deref() {
                            let cache_key = this.diff_cache_key(
                                DiffCacheKind::History { commit_oid, path },
                                repo_path,
                            );
                            this.cache_diff(cache_key, diff.clone());
                        }
                        this.history_diff = Some(diff);
                        this.history_diff_headers_expanded = false;
                        this.history_diff_syntax = None;
                        this.schedule_syntax_highlight(SyntaxSlot::HistoryDiff);
                        this.reset_uniform_scroll("history-diff-scroll");
                        this.status = encode(messages::COMMIT_DIFF_LOADED, &[]).to_string();
                    }
                });
                if self.active_tab_id() == Some(tab_id) {
                    self.code_selection
                        .clear_for(crate::ui::code_selection::CodeViewerId::HistoryDiff);
                }
            }
            UiEvent::StashFilesLoaded {
                tab_id,
                stash_oid,
                files,
                load_id,
            } => {
                let mut first_path = None;
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.stash_preview.stash_oid.as_deref() == Some(stash_oid.as_str())
                    {
                        this.stash_preview.loading_files = false;
                        this.stash_preview.files = files;
                        this.stash_preview.selected_file = None;
                        this.stash_preview.diff = None;
                        this.stash_preview.diff_headers_expanded = false;
                        first_path = this
                            .stash_preview
                            .files
                            .first()
                            .map(|file| file.path.clone());
                        if first_path.is_none() {
                            this.status = encode(messages::STASH_FILES_EMPTY, &[]).to_string();
                        }
                    }
                });
                if let Some(path) = first_path
                    && self.active_tab == Some(tab_id)
                {
                    self.select_stash_file(path, false);
                }
            }
            UiEvent::StashDiffLoaded {
                tab_id,
                stash_oid,
                path,
                diff,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.stash_preview.stash_oid.as_deref() == Some(stash_oid.as_str())
                        && this.stash_preview.selected_file.as_deref() == Some(path.as_str())
                    {
                        this.stash_preview.loading_diff = false;
                        let diff = Arc::new(diff);
                        if let Some(repo_path) = this.repo_path.as_deref() {
                            let cache_key = this.diff_cache_key(
                                DiffCacheKind::Stash { stash_oid, path },
                                repo_path,
                            );
                            this.cache_diff(cache_key, diff.clone());
                        }
                        this.stash_preview.diff = Some(diff);
                        this.stash_preview.diff_headers_expanded = false;
                        this.stash_preview.diff_syntax = None;
                        this.schedule_syntax_highlight(SyntaxSlot::StashDiff);
                        this.reset_uniform_scroll("stash-diff-scroll");
                        this.status = encode(messages::STASH_DIFF_LOADED, &[]).to_string();
                    }
                });
            }
            UiEvent::HistoryLoadFailed {
                tab_id,
                error,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    // 失败（包括被 load_id 作废的陈旧失败）都要复位加载标志，
                    // 否则操作开始 bump load_id 后若操作失败，标志永久卡住，
                    // 后续所有历史/贮藏预览加载都会被在飞守卫静默吞掉。
                    this.history_loading = HistoryLoading::default();
                    this.history_refreshing = false;
                    this.stash_preview.loading_files = false;
                    this.stash_preview.loading_diff = false;
                    if load_id == this.repository_load_id {
                        this.status = if this.main_mode == MainMode::Stash {
                            encode(messages::STASH_FAILED, &[]).to_string()
                        } else {
                            encode(messages::HISTORY_FAILED, &[]).to_string()
                        };
                        this.last_error = Some(error);
                        // 全文视图过大时自动回退到紧凑差异
                        this.revert_full_file_if_too_large_error();
                    }
                });
            }
            UiEvent::CommitTraceLoaded {
                tab_id,
                branch,
                ahead_only,
                oids,
                truncated,
                load_id,
                seq,
            } => {
                self.with_tab_context(tab_id, |this| {
                    // 仅最新代际（seq 匹配）应用：参数（分支/模式）变化必先递增 seq，
                    // 旧一代晚到的结果直接丢弃；仓库重载（load_id 失配）同样作废。
                    if seq != this.commit_graph.trace_seq || load_id != this.repository_load_id {
                        return;
                    }
                    this.commit_graph.trace_loading = false;
                    this.commit_graph.trace = Some(CommitTrace {
                        oids: Arc::new(oids.into_iter().collect()),
                        truncated,
                    });
                    let mode_label = if ahead_only {
                        text(messages::AHEAD_HEAD)
                    } else {
                        text(messages::ALL_ANCESTRY)
                    };
                    this.status = encode(messages::HIGHLIGHTED, &[("branch", &branch), ("mode", mode_label)]);
                });
            }
            UiEvent::CommitTraceLoadFailed {
                tab_id,
                error,
                load_id,
                seq,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if seq != this.commit_graph.trace_seq {
                        return;
                    }
                    this.commit_graph.trace_loading = false;
                    if load_id == this.repository_load_id {
                        this.status = encode(messages::ANCESTRY_FAILED, &[]).to_string();
                        this.last_error = Some(error);
                    }
                });
            }
            UiEvent::BranchSyncStatusLoaded {
                tab_id,
                status,
                load_id,
                request_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && request_id == this.branch_sync_request_id
                    {
                        this.branch_sync_loading = false;
                        this.branch_sync_status = status;
                    }
                });
            }
            UiEvent::BranchSyncStatusFailed {
                tab_id,
                error,
                load_id,
                request_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && request_id == this.branch_sync_request_id
                    {
                        this.branch_sync_loading = false;
                        this.branch_sync_status = None;
                        tracing::warn!("branch sync status skipped: {error}");
                    }
                });
            }
            UiEvent::SubmodulesLoaded {
                tab_id,
                items,
                load_id,
                request_id,
            } => {
                let mut should_load_remote_statuses = false;
                self.with_tab_context(tab_id, |this| {
                    if submodule_request_matches(
                        &this.submodule_dialog,
                        this.repository_load_id,
                        load_id,
                        request_id,
                    ) {
                        this.submodule_dialog.items = items;
                        this.submodule_dialog.remote_statuses.clear();
                        this.submodule_dialog.remote_loading = false;
                        this.submodule_dialog.loading = false;
                        this.submodule_dialog.loaded = true;
                        this.submodule_dialog.error = None;
                        this.submodule_dialog.remote_error = None;
                        should_load_remote_statuses = !this.submodule_dialog.items.is_empty()
                            && this.active_dialog == Some(DialogState::SubmoduleManager);
                        this.status = encode(messages::SUBMODULE_LOADED, &[]).to_string();
                    }
                });
                if should_load_remote_statuses {
                    let _ = self.with_tab_context(tab_id, |this| {
                        this.load_submodule_remote_statuses();
                    });
                }
            }
            UiEvent::SubmodulesLoadFailed {
                tab_id,
                error,
                load_id,
                request_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if submodule_request_matches(
                        &this.submodule_dialog,
                        this.repository_load_id,
                        load_id,
                        request_id,
                    ) {
                        this.submodule_dialog.items.clear();
                        this.submodule_dialog.remote_statuses.clear();
                        this.submodule_dialog.loading = false;
                        this.submodule_dialog.remote_loading = false;
                        this.submodule_dialog.loaded = false;
                        this.submodule_dialog.error = Some(error.clone());
                        this.submodule_dialog.remote_error = None;
                        this.status = encode(messages::SUBMODULE_FAILED, &[]).to_string();
                        this.last_error = Some(error);
                    }
                });
            }
            UiEvent::SubmoduleRemoteStatusesLoaded {
                tab_id,
                statuses,
                load_id,
                request_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if submodule_remote_request_matches(
                        &this.submodule_dialog,
                        this.repository_load_id,
                        load_id,
                        request_id,
                    ) {
                        this.submodule_dialog.remote_statuses = statuses.into_iter().collect();
                        this.submodule_dialog.remote_loading = false;
                        this.submodule_dialog.remote_error = None;
                        this.status = encode(messages::SUBMODULE_CHECKED, &[]).to_string();
                    }
                });
            }
            UiEvent::SubmoduleRemoteStatusesLoadFailed {
                tab_id,
                error,
                load_id,
                request_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if submodule_remote_request_matches(
                        &this.submodule_dialog,
                        this.repository_load_id,
                        load_id,
                        request_id,
                    ) {
                        this.submodule_dialog.remote_statuses = this
                            .submodule_dialog
                            .items
                            .iter()
                            .map(|module| {
                                (
                                    module.name.clone(),
                                    SubmoduleRemoteSyncStatus::Unavailable(error.clone()),
                                )
                            })
                            .collect();
                        this.submodule_dialog.remote_loading = false;
                        this.submodule_dialog.remote_error = Some(error.clone());
                        this.status = encode(messages::SUBMODULE_CHECK_FAILED, &[]).to_string();
                        tracing::warn!("submodule remote status skipped: {error}");
                    }
                });
            }
            UiEvent::BlameLoaded {
                tab_id,
                path,
                view,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    // load_id 与路径双校验：仓库重载或切换追溯文件后，
                    // 旧请求的结果不落地。
                    if load_id == this.repository_load_id
                        && this.blame.path.as_deref() == Some(path.as_str())
                    {
                        this.blame.loading = false;
                        this.blame.syntax = None;
                        this.blame.view = Some(Arc::new(view));
                        this.status = encode(messages::BLAME_LOADED, &[]).to_string();
                        this.schedule_syntax_highlight(SyntaxSlot::Blame);
                    }
                });
                if self.active_tab_id() == Some(tab_id) {
                    self.code_selection
                        .clear_for(crate::ui::code_selection::CodeViewerId::Blame);
                }
            }
            UiEvent::BlameLoadFailed {
                tab_id,
                path,
                error,
                load_id,
            } => {
                let toast_message = error.clone();
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.blame.path.as_deref() == Some(path.as_str())
                    {
                        this.blame.loading = false;
                        this.status = encode(messages::BLAME_FAILED, &[]).to_string();
                        this.last_error = Some(error);
                    }
                });
                self.notify_error(toast_message, cx);
            }
            UiEvent::SyntaxHighlighted {
                tab_id,
                slot,
                anchor,
                anchor_len,
                payload,
            } => {
                self.with_tab_context(tab_id, |this| {
                    // Arc 身份守卫：内容已被替换（或 Arc 地址被复用但行数不同）
                    // 时丢弃，避免旧高亮错配新内容。
                    let current = match slot {
                        SyntaxSlot::WorktreeDiff => this
                            .diff
                            .as_ref()
                            .map(|diff| (Arc::as_ptr(diff) as usize, diff.lines.len())),
                        SyntaxSlot::HistoryDiff => this
                            .history_diff
                            .as_ref()
                            .map(|diff| (Arc::as_ptr(diff) as usize, diff.lines.len())),
                        SyntaxSlot::RecoveryDiff => this
                            .recovery
                            .preview
                            .diff
                            .as_ref()
                            .map(|diff| (Arc::as_ptr(diff) as usize, diff.lines.len())),
                        SyntaxSlot::StashDiff => this
                            .stash_preview
                            .diff
                            .as_ref()
                            .map(|diff| (Arc::as_ptr(diff) as usize, diff.lines.len())),
                        SyntaxSlot::BrowseDiff => this
                            .browse
                            .diff
                            .as_ref()
                            .map(|diff| (Arc::as_ptr(diff) as usize, diff.lines.len())),
                        SyntaxSlot::Blame => this
                            .blame
                            .view
                            .as_ref()
                            .map(|view| (Arc::as_ptr(view) as usize, view.lines.len())),
                        SyntaxSlot::BrowseContent => this
                            .browse
                            .content
                            .as_ref()
                            .map(|content| (Arc::as_ptr(content) as usize, content.lines.len())),
                    };
                    if current != Some((anchor, anchor_len)) {
                        return;
                    }
                    match (slot, payload) {
                        (SyntaxSlot::WorktreeDiff, SyntaxHighlightPayload::Diff(highlights)) => {
                            this.diff_syntax = highlights;
                        }
                        (SyntaxSlot::HistoryDiff, SyntaxHighlightPayload::Diff(highlights)) => {
                            this.history_diff_syntax = highlights;
                        }
                        (SyntaxSlot::RecoveryDiff, SyntaxHighlightPayload::Diff(highlights)) => {
                            this.recovery.preview.diff_syntax = highlights;
                        }
                        (SyntaxSlot::StashDiff, SyntaxHighlightPayload::Diff(highlights)) => {
                            this.stash_preview.diff_syntax = highlights;
                        }
                        (SyntaxSlot::BrowseDiff, SyntaxHighlightPayload::Diff(highlights)) => {
                            this.browse.diff_syntax = highlights;
                        }
                        (SyntaxSlot::Blame, SyntaxHighlightPayload::Syntax(spans)) => {
                            this.blame.syntax = spans;
                        }
                        (SyntaxSlot::BrowseContent, SyntaxHighlightPayload::Syntax(spans)) => {
                            this.browse.content_syntax = spans;
                        }
                        _ => {}
                    }
                });
            }
            UiEvent::ConflictSyntaxHighlighted {
                tab_id,
                path,
                pane,
                seq,
                spans,
            } => {
                self.with_tab_context(tab_id, |this| {
                    if !this.conflict_workbench.files.contains_key(&path) {
                        return;
                    }
                    let Some(entry) = this.conflict_workbench.syntax.get_mut(&path) else {
                        return;
                    };
                    match pane {
                        ConflictSyntaxPane::Ours => entry.ours = spans,
                        ConflictSyntaxPane::Theirs => entry.theirs = spans,
                        // 草稿已再次变更（更新的调度在飞）时丢弃旧结果
                        ConflictSyntaxPane::Draft => {
                            if entry.draft_seq == seq {
                                entry.draft = spans;
                            }
                        }
                    }
                });
            }
            UiEvent::BrowseTargetResolved {
                target_generation,
                tab_id,
                target,
                load_id,
            } => {
                if !self.tab(tab_id).is_some_and(|tab| tab.browse.target_generation == target_generation) {
                    return;
                }
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        this.browse.target = Some(target);
                        match this.browse.list_mode {
                            BrowseListMode::Tree => {
                                // 浏览模式自动加载根目录树。
                                this.load_browse_tree(PathBuf::new());
                            }
                            BrowseListMode::Compare => {
                                // 比较模式只加载差异文件列表，避免遍历完整文件树。
                                this.load_browse_compare_files();
                            }
                        }
                    }
                });
            }
            UiEvent::BrowseTreeLoaded {
                target_generation,
                tab_id,
                dir_path,
                entries,
                load_id,
            } => {
                if !self.tab(tab_id).is_some_and(|tab| tab.browse.target_generation == target_generation) {
                    return;
                }
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id {
                        this.browse.loading_tree = false;
                        this.browse.entries_by_dir.insert(dir_path, entries);
                    }
                });
            }
            UiEvent::BrowseAllFilesLoaded {
                tab_id,
                target_oid,
                files,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let target_matches = this
                        .browse
                        .target
                        .as_ref()
                        .is_some_and(|target| target.commit_oid == target_oid);
                    if load_id == this.repository_load_id && target_matches {
                        this.browse.loading_all_files = false;
                        this.browse.all_files = Some((target_oid, Arc::new(files)));
                    }
                });
            }
            UiEvent::BrowseCompareFilesLoaded {
                tab_id,
                target_oid,
                files,
                load_id,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let target_matches = this
                        .browse
                        .target
                        .as_ref()
                        .is_some_and(|target| target.commit_oid == target_oid);
                    if load_id == this.repository_load_id
                        && target_matches
                        && this.browse.list_mode == BrowseListMode::Compare
                    {
                        this.browse.compare_loading = false;
                        this.browse.compare_files = files;
                        if let Some(first) = this.browse.compare_files.first().cloned() {
                            this.status =
                                encode(messages::DIFF_FILES_LOADED, &[("count", &this.browse.compare_files.len().to_string())]);
                            this.select_browse_compare_file(first);
                        } else {
                            this.browse.selected_file = None;
                            this.browse.selected_compare_file = None;
                            this.browse.content = None;
                            this.browse.diff = None;
                            this.browse.diff_headers_expanded = false;
                            this.status = encode(messages::NO_BRANCH_DIFF, &[]).to_string();
                        }
                    }
                });
            }
            UiEvent::BrowseFileContentLoaded {
                target_generation,
                tab_id,
                path,
                content,
                load_id,
            } => {
                if !self.tab(tab_id).is_some_and(|tab| tab.browse.target_generation == target_generation) {
                    return;
                }
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.browse.selected_file.as_deref() == Some(std::path::Path::new(&path))
                        && this.browse.view_mode == BrowseViewMode::Content
                    {
                        this.browse.loading_content = false;
                        this.browse.content_syntax = None;
                        this.browse.content = Some(Arc::new(content));
                        this.status = encode(messages::FILE_LOADED, &[]).to_string();
                        this.schedule_syntax_highlight(SyntaxSlot::BrowseContent);
                        // 若本次加载由 Wiki 源码跳转发起，落位目标行高亮并居中滚动。
                        let pending_matches = this
                            .browse
                            .pending_file
                            .as_deref()
                            .is_some_and(|p| p == std::path::Path::new(&path));
                        if pending_matches {
                            this.browse.pending_file = None;
                            let highlight = this.browse.pending_highlight_lines.take();
                            this.browse.highlight_lines = highlight.clone();
                            if let Some(range) = highlight {
                                let row = (*range.start()).saturating_sub(1);
                                this.uniform_scroll_handle("browse-content-scroll")
                                    .scroll_to_item(row, gpui::ScrollStrategy::Center);
                            }
                        }
                        if this.browse.code_search.open {
                            this.refresh_browse_code_search(false);
                        }
                    }
                });
                if self.active_tab_id() == Some(tab_id) {
                    self.code_selection
                        .clear_for(crate::ui::code_selection::CodeViewerId::BrowseContent);
                }
            }
            UiEvent::BrowseFileDiffLoaded {
                target_generation,
                tab_id,
                path,
                diff,
                load_id,
            } => {
                if !self.tab(tab_id).is_some_and(|tab| tab.browse.target_generation == target_generation) {
                    return;
                }
                self.with_tab_context(tab_id, |this| {
                    if load_id == this.repository_load_id
                        && this.browse.selected_file.as_deref() == Some(std::path::Path::new(&path))
                        && this.browse.view_mode == BrowseViewMode::Diff
                    {
                        this.browse.loading_diff = false;
                        this.browse.diff_syntax = None;
                        this.browse.diff = Some(Arc::new(diff));
                        this.browse.diff_headers_expanded = false;
                        this.status = encode(messages::DIFF_LOADED, &[]).to_string();
                        this.schedule_syntax_highlight(SyntaxSlot::BrowseDiff);
                        if this.browse.code_search.open {
                            this.refresh_browse_code_search(false);
                        }
                    }
                });
                if self.active_tab_id() == Some(tab_id) {
                    self.code_selection
                        .clear_for(crate::ui::code_selection::CodeViewerId::BrowseDiff);
                }
            }
            UiEvent::OperationFailed { tab_id, error } => {
                let toast_message = error.clone();
                // 全局测试失败路径带 tab_id=None：定向复位借用的来源 tab。
                if tab_id.is_none() {
                    self.end_global_test_busy();
                }
                self.apply_status_event(tab_id, |this| {
                    this.busy = false;
                    this.operation_blocker = OperationBlocker::None;
                    this.operation_blocker_started = None;
                    this.remote_branch_operation.refreshing = false;
                    this.operation_kind = OperationKind::Local;
                    this.loading = RepositoryLoading::default();
                    this.browse.loading_all_files = false;
                    this.status = encode(messages::OPERATION_FAILED, &[]).to_string();
                    this.last_error = Some(error);
                    // 全文视图过大时自动回退到紧凑差异
                    this.revert_full_file_if_too_large_error();
                });
                self.notify_error(toast_message, cx);
            }
            UiEvent::CheckoutBlocked { tab_id, target } => {
                // 切换被未提交修改阻止：工作区与 HEAD 均未改动。清理操作态后
                // 弹窗询问是否贮藏后重试；tab 已关闭时不再弹。
                if let Some(tab_id) = tab_id
                    && self.tab(tab_id).is_none()
                {
                    return;
                }
                self.apply_status_event(tab_id, |this| {
                    this.busy = false;
                    this.operation_blocker = OperationBlocker::None;
                    this.operation_blocker_started = None;
                    this.remote_branch_operation.refreshing = false;
                    this.operation_kind = OperationKind::Local;
                    this.loading = RepositoryLoading::default();
                    this.status = encode(messages::CHECKOUT_BLOCKED, &[]).to_string();
                    this.last_error = None;
                });
                self.close_popups();
                self.active_dialog = Some(DialogState::ConfirmCarryCheckout { target });
            }
            UiEvent::OperationNotice { tab_id, message } => {
                if let Some(tab_id) = tab_id
                    && self.tab(tab_id).is_none()
                {
                    return;
                }
                self.notify_warning(message, cx);
            }
            UiEvent::CredentialRequested {
                tab_id,
                request,
                response_tx,
            } => {
                if tab_id.is_some_and(|tab_id| self.tab(tab_id).is_none()) {
                    if let Ok(mut response_tx) = response_tx.lock()
                        && let Some(response_tx) = response_tx.take()
                    {
                        let _ = response_tx.send(Ok(None));
                    }
                    return;
                }
                self.apply_status_event(tab_id, |this| {
                    this.status = encode(messages::CREDENTIAL_REQUIRED, &[]).to_string();
                });
                self.notify_toast(AppToastKind::Info, encode(messages::CREDENTIAL_HINT, &[]), cx);
                let pending = PendingCredential {
                    tab_id,
                    request,
                    response_tx,
                };
                // 仅当请求被提升为当前待处理时才准备表单：排队中的请求不能
                // 重置表单——那会用旧请求的参数覆盖用户正在输入的内容。
                if self.enqueue_credential_request(pending) {
                    self.prepare_current_credential_prompt();
                }
            }
            UiEvent::ProxyTestFinished { message } => {
                let toast_message = message.clone();
                self.end_global_test_busy();
                self.operation_blocker = OperationBlocker::None;
                self.operation_blocker_started = None;
                self.status = message;
                self.last_error = None;
                self.notify_success(toast_message, cx);
            }
            UiEvent::WorkflowProgress { identity, entry } => {
                if !self.tab(identity.tab_id).is_some_and(|tab| identity.matches_tab(tab)) {
                    return;
                }
                self.with_tab_context(identity.tab_id, |this| {
                    if identity.definition_is_current(&this.workflow_state) {
                        this.status = entry.message.clone();
                        this.workflow_state.log.push(entry);
                    }
                });
            }
            UiEvent::CodeIndexProgress {
                task_id,
                repo_path,
                message,
                done,
                total,
            } => {
                self.handle_code_index_progress(task_id, repo_path, message, done, total);
                cx.notify();
            }
            UiEvent::CodeIndexFinished { task_id, repo_path, stats } => {
                self.handle_code_index_finished(task_id, repo_path, stats, cx);
            }
            UiEvent::CodeIndexCancelled { task_id, repo_path } => {
                self.handle_code_index_cancelled(task_id, repo_path, cx);
            }
            UiEvent::CodeIndexFailed { task_id, repo_path, error } => {
                self.handle_code_index_failed(task_id, repo_path, error, cx);
            }
            UiEvent::AppSearchRepositoryLoaded { request_id, path, result } => {
                self.handle_app_search_repository_loaded(request_id, path, result);
            }
            UiEvent::CodeIndexStatsLoaded { request_id, repo_path, stats } => {
                self.handle_code_index_stats_loaded(request_id, repo_path, stats);
                cx.notify();
            }
            UiEvent::WorkflowTemplatesLoaded { request_id, result } => {
                self.apply_workflow_templates(request_id, result, cx);
            }
            UiEvent::WorkflowBrowserCleanupFinished { warnings } => {
                for warning in warnings { self.notify_warning(warning, cx); }
            }
            UiEvent::WorkflowRemoteCatalogLoaded { request_id, result } => {
                self.apply_remote_workflow_catalog(request_id, result, cx);
            }
            UiEvent::WorkflowRemoteTemplateDownloaded { file_name, result } => {
                self.apply_remote_workflow_download(file_name, result, cx);
            }
            UiEvent::AiExtensionsLoaded { request_id, result } => {
                self.apply_ai_extensions_loaded(request_id, result);
                cx.notify();
            }
            UiEvent::AiSkillPreviewed { request_id, result } => {
                self.apply_ai_skill_preview(request_id, result);
                cx.notify();
            }
            UiEvent::AiMcpToolsInspected { request_id, command, args, result } => {
                self.apply_ai_mcp_tools(request_id, command, args, result);
                cx.notify();
            }
            UiEvent::AiExtensionChanged { request_id, result } => {
                self.apply_ai_extension_change(request_id, result, cx);
            }
            UiEvent::WorkflowBrowserRuntimeProgress { request_id, message } => {
                if self.browser_runtime_request_id == request_id && self.browser_runtime_downloading {
                    self.browser_runtime_notice = Some(message);
                    cx.notify();
                }
            }
            UiEvent::WorkflowBrowserRuntimeFinished { request_id, result } => {
                self.apply_browser_runtime_finished(request_id, result, cx);
            }
            UiEvent::WorkflowFinished {
                identity,
                message,
                snapshot,
                log,
                cleanup_warnings,
            } => {
                if !self.tab(identity.tab_id).is_some_and(|tab| identity.matches_tab(tab)) {
                    return;
                }
                let tab_id = identity.tab_id;
                let toast_message = message.clone();
                let mut full_status_request = None;
                let mut sync_request = None;
                self.with_tab_context(tab_id, |this| {
                    let current_definition = identity.definition_is_current(&this.workflow_state);
                    let updated = this.active_tab_state_mut().sync_workflow_merge_message(&identity, Some(&snapshot));
                    if updated && !snapshot.merge_in_progress {
                        this.scroll_handle("commit-message-input-scroll").set_offset(gpui::point(px(0.0), px(0.0)));
                    }
                    this.workflow_state.active_run = None;
                    this.busy = false;
                    this.operation_blocker = OperationBlocker::None;
                    this.operation_blocker_started = None;
                    this.operation_kind = OperationKind::Local;
                    this.loading = RepositoryLoading::default();
                    this.status = if current_definition { message } else { encode(messages::PREVIOUS_WORKFLOW, &[]).into() };
                    this.last_error = None;
                    if current_definition {
                        this.workflow_state.log = log;
                    }
                    this.repo_path = Some(snapshot.path.clone());
                    this.sync_selected_remote(&snapshot);
                    this.change_indexes = ChangeListIndexes::rebuild(&snapshot.changes);
                    this.snapshot = Some(snapshot);
                    this.prune_stash_preview();
                    this.sync_conflict_mode_with_snapshot();
                    this.prune_change_selection();
                    this.diff = None;
                    this.diff_headers_expanded = false;
                    this.reset_uniform_scroll("diff-scroll");
                    this.refresh_history();
                    this.scroll_local_branch_to_current();
                    // 工作流可能执行拉取/提交等操作，历史列表存在时后台刷新
                    this.reload_history_after_change();
                    full_status_request = this
                        .repo_path
                        .clone()
                        .map(|path| (tab_id, path, this.repository_load_id));
                    this.loading.status_full = true;
                    sync_request = this.prepare_branch_sync_status_request();
                });
                if let Some((tab_id, path, load_id)) = full_status_request {
                    self.load_full_status_for_tab(tab_id, path, load_id, encode(messages::STATUS_COMPLETED, &[]).to_string());
                }
                if let Some((tab_id, path, remote, load_id, request_id)) = sync_request {
                    self.load_branch_sync_status_for_tab(tab_id, path, remote, load_id, request_id);
                }
                self.notify_completion(&toast_message, cx);
                for warning in cleanup_warnings { self.notify_warning(warning, cx); }
            }
            UiEvent::WorkflowStopped { identity, error, cancelled, snapshot, cleanup_warnings } => {
                if !self.tab(identity.tab_id).is_some_and(|tab| identity.matches_tab(tab)) {
                    return;
                }
                let tab_id = identity.tab_id;
                for warning in cleanup_warnings { self.notify_warning(warning, cx); }
                let mut full_status_request = None;
                let mut sync_request = None;
                self.with_tab_context(tab_id, |this| {
                    let current_definition = identity.definition_is_current(&this.workflow_state);
                    let updated = this.active_tab_state_mut().sync_workflow_merge_message(&identity, snapshot.as_ref());
                    if updated && snapshot.as_ref().is_some_and(|snapshot| !snapshot.merge_in_progress) {
                        this.scroll_handle("commit-message-input-scroll").set_offset(gpui::point(px(0.0), px(0.0)));
                    }
                    this.workflow_state.active_run = None;
                    this.busy = false;
                    this.operation_blocker = OperationBlocker::None;
                    this.operation_blocker_started = None;
                    this.operation_kind = OperationKind::Local;
                    this.loading = RepositoryLoading::default();
                    if current_definition {
                        this.workflow_state.log.push(WorkflowLogEntry::from(error.clone()));
                        this.status = if cancelled { encode(messages::WORKFLOW_CANCELLED, &[]).into() } else { encode(messages::WORKFLOW_FAILED, &[]).into() };
                        this.last_error = if cancelled { None } else { Some(error.clone()) };
                    }
                    if let Some(snapshot) = snapshot {
                        this.repo_path = Some(snapshot.path.clone());
                        this.sync_selected_remote(&snapshot);
                        this.change_indexes = ChangeListIndexes::rebuild(&snapshot.changes);
                        this.snapshot = Some(snapshot);
                        this.prune_stash_preview();
                        this.sync_conflict_mode_with_snapshot();
                        this.prune_change_selection();
                        this.diff = None;
                        this.diff_headers_expanded = false;
                        this.reset_uniform_scroll("diff-scroll");
                        this.refresh_history();
                        this.scroll_local_branch_to_current();
                        this.reload_history_after_change();
                        full_status_request = this.repo_path.clone()
                            .map(|path| (tab_id, path, this.repository_load_id));
                        this.loading.status_full = true;
                        sync_request = this.prepare_branch_sync_status_request();
                    }
                });
                if let Some((tab_id, path, load_id)) = full_status_request {
                    self.load_full_status_for_tab(tab_id, path, load_id, encode(messages::STATUS_COMPLETED, &[]).to_string());
                }
                if let Some((tab_id, path, remote, load_id, request_id)) = sync_request {
                    self.load_branch_sync_status_for_tab(tab_id, path, remote, load_id, request_id);
                }
                if cancelled {
                    self.notify_warning(error, cx);
                } else {
                    self.notify_error(error, cx);
                }
            }
            UiEvent::OpenRepositoryFolderSelected { path } => {
                if let Some(path) = path {
                    #[cfg(windows)]
                    self.open_external_directories(vec![path], cx);
                    #[cfg(not(windows))]
                    self.open_repo(path, cx);
                } else {
                    self.status = encode(messages::FOLDER_CANCELLED, &[]).to_string();
                    self.last_error = None;
                }
            }
            UiEvent::CloneTargetFolderSelected { path } => {
                if let Some(path) = path {
                    self.clone_path.set_value(path.display().to_string());
                    self.last_error = None;
                } else {
                    self.status = encode(messages::CLONE_FOLDER_CANCELLED, &[]).to_string();
                    self.last_error = None;
                }
            }
            UiEvent::ExternalMergeExecutableSelected { path } => {
                self.external_merge_detection = None;
                if let Some(path) = path {
                    self.external_merge_intellij_path
                        .set_value(path.display().to_string());
                    self.external_merge_enabled_form = true;
                    self.status = encode(messages::IDEA_SELECTED, &[("path", &path.display().to_string())]);
                    self.last_error = None;
                } else {
                    self.status = encode(messages::IDEA_CANCELLED, &[]).to_string();
                    self.last_error = None;
                }
            }
            UiEvent::AiWorkflowTemplateGenerated { task_id, content } => {
                let Some(kind @ crate::AiThinkingTaskKind::WorkflowTemplate { .. }) = self.ai_thinking_task_kind(task_id) else {
                    return;
                };
                let target_alive = kind.owns_workflow_session(self.workflow_editor_session_id());
                self.finish_ai_thinking_task(task_id);
                if target_alive {
                    self.handle_ai_workflow_template_generated(content, cx);
                } else {
                    self.notify_warning(encode(messages::AI_SESSION_CHANGED, &[]), cx);
                }
            }
            UiEvent::AiCommitMessageGenerated { task_id, tab_id, field_uid, message } => {
                if self.ai_thinking_task.as_ref().map(|task| task.id) != Some(task_id) {
                    return;
                }
                self.finish_ai_thinking_task(task_id);
                self.ai_commit_loading = false;
                // 兜底守卫：空结果不覆盖输入框（避免清掉用户草稿）并显式提示。
                // 正常路径已在生成任务里按空正文报错，这里防御未来回归。
                if message.trim().is_empty() {
                    self.status = encode(messages::AI_NO_COMMIT, &[]).into();
                    self.last_error = Some(encode(messages::AI_EMPTY_COMMIT, &[]).into());
                    self.notify_error(encode(messages::AI_EMPTY_COMMIT, &[]), cx);
                } else {
                    // 流式期间已逐段填入输入框，这里用最终结果做一次干净覆盖，
                    // 确保最终的 trim 和换行规范化。
                    let Some(tab) = self.tab_mut(tab_id).filter(|tab| tab.commit_message.uid == field_uid) else {
                        return;
                    };
                    tab.commit_message.set_value(message);
                    tab.status = encode(messages::AI_COMMIT_COMPLETED, &[]).into();
                    tab.last_error = None;
                }
            }
            UiEvent::AiReviewGenerated {
                generation,
                review,
                saved,
            } => {
                self.ai_review_running_tasks = self.ai_review_running_tasks.saturating_sub(1);
                if self.ai_review_active_generation == Some(generation) {
                    self.ai_review_loading = false;
                    self.ai_review_cancel = None;
                    self.ai_review_progress = None;
                    // live 缓冲定格为正式结果（同一数据源），清空避免重复展示。
                    self.ai_review_live_reasoning.clear();
                    self.ai_review_live_content.clear();
                    self.ai_review_loaded_label = None;
                    self.ai_review = Some(Arc::new(review));
                    self.status = if saved {
                        encode(messages::REVIEW_SAVED, &[]).into()
                    } else {
                        encode(messages::REVIEW_UNSAVED, &[]).into()
                    };
                    self.last_error = None;
                } else {
                    // 后台分离任务完成：落盘已在任务线程做完，提示可去历史查看。
                    let message = if saved {
                        encode(messages::BACKGROUND_REVIEW_SAVED, &[]).to_string()
                    } else {
                        encode(messages::BACKGROUND_REVIEW_UNSAVED, &[]).to_string()
                    };
                    self.status = message.clone();
                    self.notify_completion(&message, cx);
                }
            }
            UiEvent::AiReviewStepAdded { generation, step } => {
                // 代际守卫：UI 已分离（切目标/取消）的旧任务事件不进面板。
                if self.ai_review_active_generation == Some(generation) {
                    // 保留已完成评审的轨迹直到新评审开始覆盖（generate 时清空）。
                    // 思维链/中间正文步骤落定后，对应 live 区让位于正式时间线行。
                    match &step {
                        AiReviewStep::Reasoning { .. } => self.ai_review_live_reasoning.clear(),
                        AiReviewStep::Message { .. } => self.ai_review_live_content.clear(),
                        AiReviewStep::ToolCall { .. } => {}
                    }
                    self.ai_review_steps.push(step);
                }
            }
            UiEvent::AiReviewProgress {
                generation,
                message,
            } => {
                if self.ai_review_active_generation == Some(generation) {
                    // 新一轮开始：清上一轮的 live 思维链（正文 live 只属于末轮，
                    // 也在换轮时清空避免中轮正文残留）。
                    self.ai_review_live_reasoning.clear();
                    self.ai_review_live_content.clear();
                    // 进度同时落状态栏，与其它 AI 任务一致。
                    self.status = message.clone();
                    self.ai_review_progress = Some(message);
                }
            }
            UiEvent::AiReviewDelta {
                generation,
                content_delta,
                reasoning_delta,
            } => {
                if self.ai_review_active_generation == Some(generation) {
                    if let Some(delta) = content_delta {
                        self.ai_review_live_content.push_str(&delta);
                    }
                    if let Some(delta) = reasoning_delta {
                        self.ai_review_live_reasoning.push_str(&delta);
                    }
                }
            }
            UiEvent::AiReviewFailed { generation, error } => {
                self.ai_review_running_tasks = self.ai_review_running_tasks.saturating_sub(1);
                if self.ai_review_active_generation == Some(generation) {
                    self.ai_review_loading = false;
                    self.ai_review_cancel = None;
                    self.ai_review_progress = None;
                    self.ai_review_live_reasoning.clear();
                    self.ai_review_live_content.clear();
                    // 失败保留已产生的轨迹（可检查模型做了什么）。
                    self.status = encode(messages::AI_FAILED, &[]).into();
                    self.last_error = Some(error.clone());
                    self.notify_error(khaslana::ui_i18n::encode_with_messages(messages::AI_FAILED_ERROR, &[], &[("error", &error)]), cx);
                } else {
                    // 后台分离任务失败：不打断用户，仅状态栏可见。
                    self.status = khaslana::ui_i18n::encode_with_messages(messages::BACKGROUND_REVIEW_FAILED, &[], &[("error", &error)]);
                }
            }
            UiEvent::AiReviewCancelled => {
                // 取消时 UI 已即时复位，这里只做在途计数归位。
                self.ai_review_running_tasks = self.ai_review_running_tasks.saturating_sub(1);
            }
            UiEvent::AiReviewHistoryLoaded { records } => {
                if let Some(state) = self.ai_review_history.as_mut() {
                    state.loading = false;
                    state.records = records;
                }
            }
            UiEvent::AiReviewHistoryLoadFailed { error } => {
                if let Some(state) = self.ai_review_history.as_mut() {
                    state.loading = false;
                    state.error = Some(error);
                }
            }
            UiEvent::AiConflictMergeProgress {
                path,
                segment,
                total,
            } => {
                // 分段模式下的进度提示：进度归属当前运行的合并任务（按任务
                // 身份 + 路径寻址）且仍是选中文件时才更新状态栏，避免生成
                // 期间切换文件后被旧任务的进度占据。整文件模式只有一段，
                // 不发送该事件。
                if self.ai_thinking_owns_conflict_path(&path)
                    && self.conflict_workbench.selected_path.as_deref() == Some(path.as_str())
                {
                    self.status = encode(messages::AI_MERGE_GENERATING, &[("segment", &segment.to_string()), ("total", &total.to_string())]);
                }
            }
            UiEvent::AiConflictMergeGenerated {
                task_id,
                tab_id,
                session_id,
                original_draft,
                path,
                draft,
            } => {
                if self.ai_thinking_task.as_ref().map(|task| task.id) != Some(task_id) {
                    return;
                }
                self.finish_ai_thinking_task(task_id);
                self.ai_conflict_loading = false;
                if self.active_tab_id() != Some(tab_id) || self.conflict_workbench.session_id != session_id
                    || !self.conflict_workbench.files.get(&path).is_some_and(|view| view.draft == original_draft) {
                    self.with_tab_context(tab_id, |this| {
                        if this.conflict_workbench.session_id == session_id && this.conflict_workbench.files.contains_key(&path) {
                            this.conflict_workbench.ai_suggestions.insert(path, draft);
                        }
                    });
                    self.status = encode(messages::AI_MERGE_CHANGED, &[]).into();
                    return;
                }
                match self.conflict_workbench.files.get_mut(&path) {
                    Some(view) if view.kind == ConflictFileKind::Text => {
                        // Merged 写入：被覆盖块标记「已合并」（绿色），不再
                        // 计入未处理，也不触发手工修改横幅。
                        view.set_merged_draft(draft);
                        self.sync_conflict_editor_from_state();
                        // 草稿整体替换后重算结果区语法高亮
                        self.schedule_conflict_syntax_for_selected(&[ConflictSyntaxPane::Draft]);
                        self.status = encode(messages::AI_MERGE_APPLIED, &[]).into();
                        self.last_error = None;
                        self.notify_success(encode(messages::AI_MERGE_APPLIED, &[]), cx);
                    }
                    // 生成期间冲突被解决、文件被移出列表或切换了标签页：
                    // 结果无处安放，仅状态栏说明，不弹错误。
                    _ => {
                        self.status = encode(messages::AI_MERGE_STALE, &[]).into();
                    }
                }
            }
            UiEvent::AiRequestFailed { task_id, error } => {
                // 共用失败事件按任务身份路由：只复位所属业务的 loading 与
                // 回填目标，迟到/无关任务的失败不碰其他业务（审查 R8）。
                let Some(kind) = self.ai_thinking_task_kind(task_id) else {
                    return;
                };
                match &kind {
                    crate::AiThinkingTaskKind::CommitMessage => self.ai_commit_loading = false,
                    crate::AiThinkingTaskKind::ConflictMerge { .. } => {
                        self.ai_conflict_loading = false
                    }
                    // 工作流模板的 loading 复位与错误条回写由
                    // handle_ai_workflow_template_failed 负责（字段私有）。
                    crate::AiThinkingTaskKind::WorkflowTemplate { .. } => {}
                }
                self.finish_ai_thinking_task(task_id);
                // 工作流模板编辑器的 AI 生成失败：错误写进编辑器内错误条
                // （弹窗仍开着，用户可直接改需求重试）。仅当失败归属它。
                if kind.owns_workflow_session(self.workflow_editor_session_id()) {
                    self.handle_ai_workflow_template_failed(&error);
                }
                // 评审失败走带代际的 AiReviewFailed（旧任务的失败不能
                // 误复位当前附着任务的状态）。
                // 测试连接失败时也要解锁借用的 busy，否则按钮永久禁用。
                self.end_global_test_busy();
                // 失败提示走右下角 toast + 状态栏双通道，仅靠状态栏小字极易被错过。
                self.status = encode(messages::AI_FAILED, &[]).into();
                self.last_error = Some(error.clone());
                self.notify_error(khaslana::ui_i18n::encode_with_messages(messages::AI_FAILED_ERROR, &[], &[("error", &error)]), cx);
            }
            UiEvent::AiThinkingDelta {
                task_id,
                content_delta,
                reasoning_delta,
            } => {
                // 只接受当前运行任务的增量；身份不匹配（迟到/其他任务）丢弃。
                if self.ai_thinking_task.as_ref().map(|task| task.id) != Some(task_id) {
                    return;
                }
                // 思考弹窗已关闭（后台运行）时丢弃增量：任务继续跑，结果
                // 仍由完成事件回传（toast / 输入框回填）。
                let Some(overlay) = self.ai_thinking_overlay.as_mut() else {
                    return;
                };
                overlay.reasoning.push_str(&reasoning_delta);
                if let Some(delta) = content_delta {
                    overlay.content.push_str(&delta);
                }
                // 钉底跟随不在这里做：事件时机的 max_offset 是上一帧的，
                // 会恒落后一帧；改由弹窗内容末位 canvas 的 prepaint 按内容
                // 长度键门控执行（见 render_ai_thinking_overlay）。
            }
            UiEvent::AiConnectionTested { request_id, message } => {
                if !self.ai_extensions.connection_test.finish(request_id, Ok(message.clone())) {
                    return;
                }
                self.end_global_test_busy();
                self.status = message.clone();
                self.last_error = None;
                self.notify_completion(&message, cx);
            }
            UiEvent::AiConnectionTestFailed { request_id, error } => {
                if !self.ai_extensions.connection_test.finish(request_id, Err(error.clone())) {
                    return;
                }
                // 连接测试失败（不属于一次性生成任务）：只解锁借用的 busy
                // 并提示，不碰任何思考弹窗/加载标志。
                self.end_global_test_busy();
                self.status = encode(messages::AI_FAILED, &[]).into();
                self.last_error = Some(error.clone());
                self.notify_error(khaslana::ui_i18n::encode_with_messages(messages::AI_FAILED_ERROR, &[], &[("error", &error)]), cx);
            }
            // ── 更新事件 ──
            UiEvent::UpdateCheckFinished {
                manifest,
                asset,
                trigger,
            } => {
                self.update_checking = false;
                let known_version = self
                    .available_update
                    .as_ref()
                    .map(|known| known.version.clone());
                self.available_update = Some(manifest.clone());
                self.status = encode(messages::UPDATE_FOUND, &[("version", &manifest.version.to_string())]);
                self.last_error = None;
                #[cfg(windows)]
                let opening_directory = self.directory_requests.has_pending();
                #[cfg(not(windows))]
                let opening_directory = false;
                if trigger == UpdateCheckTrigger::Periodic
                    || (trigger == UpdateCheckTrigger::Startup && opening_directory)
                {
                    // 启动更新不覆盖外部目录的初始化确认，沿用周期检查的气泡入口。
                    // 同版本已提示过（点 ✕ / 超时消失 = 稍后）不再重复打扰，
                    // 设置页常驻「发现新版本」卡片仍可查。
                    if let Some(message) =
                        periodic_update_found_toast(known_version.as_deref(), &manifest.version)
                    {
                        self.notify_toast_with_action(
                            AppToastKind::Info,
                            message,
                            ToastAction::OpenUpdateSettings,
                            cx,
                        );
                    }
                } else {
                    self.active_dialog = Some(DialogState::NewVersionAvailable {
                        version: manifest.version.clone(),
                        notes: manifest.notes.clone(),
                        published_at: manifest.published_at.clone(),
                        size: asset.size,
                    });
                }
            }
            UiEvent::UpdateCheckFailed { error, trigger } => {
                self.update_checking = false;
                // 周期静默检查：无新版本 / 网络失败等完全无反馈。
                if trigger == UpdateCheckTrigger::Periodic {
                    return;
                }
                if !error.is_empty() {
                    self.update_error = Some(error.clone());
                    self.status = error.clone();
                    // 手动检查弹气泡反馈（成功发现最新=成功气泡、真失败=
                    // 错误气泡）；启动自动检查保持安静，仅状态栏与设置页错误条。
                    if let Some((kind, message)) = update_check_feedback(&error, trigger) {
                        self.notify_toast(kind, message, cx);
                    }
                }
            }
            UiEvent::UpdateDownloadProgress { downloaded, total } => {
                let mb_down = downloaded as f64 / 1_048_576.0;
                let mb_total = total as f64 / 1_048_576.0;
                self.update_download_progress =
                    Some(format!("{:.1} MB / {:.1} MB", mb_down, mb_total));
                // 原始字节数供任务栏确定态进度；MB 文案仍供弹窗显示。
                self.update_download_done = downloaded;
                self.update_download_total = total;
            }
            UiEvent::UpdateReadyToInstall {
                staging_dir,
                manifest,
            } => {
                self.update_downloading = false;
                self.update_download_progress = None;
                self.update_download_done = 0;
                self.update_download_total = 0;
                self.status = encode(messages::UPDATE_READY, &[("version", &manifest.version.to_string())]);
                self.last_error = None;
                self.active_dialog = Some(DialogState::ConfirmInstallUpdate {
                    version: manifest.version.clone(),
                });
                // 保存 staging_dir 以便安装
                self.available_update = Some(manifest);
                self.staging_dir_for_install = Some(staging_dir);
            }
            UiEvent::UpdateInstallFailed { error } => {
                self.update_downloading = false;
                self.update_download_progress = None;
                self.update_download_done = 0;
                self.update_download_total = 0;
                self.update_error = Some(error.clone());
                self.status = encode(messages::UPDATE_FAILED, &[]).into();
                self.notify_toast(AppToastKind::Error, khaslana::ui_i18n::encode_with_messages(messages::UPDATE_FAILED_ERROR, &[], &[("error", &error)]), cx);
            }
            UiEvent::BackgroundTaskPanicked { message } => {
                // 远程任务自行捕获异常并按连接和请求收尾，其他任务不能解锁它的写入。
                for tab in self.tabs.iter_mut().filter(|tab| tab.remote_workspace.is_none()) {
                    tab.pending_search_branch = None;
                    if let Some(run) = tab.workflow_state.active_run.take() {
                        run.control.cancel();
                    }
                    tab.busy = false;
                    tab.loading = RepositoryLoading::default();
                    tab.history_loading = HistoryLoading::default();
                }
                // Wiki 有独立的任务身份和异常收尾，不应取消其他仓库正在运行的生成。
                self.active_repository_loads = 0;
                // 全局一次性标志同样复位：AI 生成（commit/冲突合并）、思考
                // 弹窗、全局 busy 槽位、更新下载与工作流编辑器的 AI 生成
                // 标志——任何一项卡死都会永久阻断对应入口（按钮禁用 /
                // 「已有操作正在运行」）。
                self.ai_commit_loading = false;
                self.ai_conflict_loading = false;
                // 运行态与可见态都清掉：任务体的第二层 catch_unwind 通常已
                // 发过带身份的 AiRequestFailed（迟到事件被身份守卫丢弃），
                // 这里保守释放互斥槽，否则永久挡掉后续一次性 AI 生成。
                self.ai_thinking_task = None;
                self.close_ai_thinking_overlay();
                // 克隆任务槽同样保守释放，否则永久挡掉后续克隆；不在此清理
                // 目标目录——panic 的可能不是克隆任务，误删会与仍在运行的
                // 克隆竞争。残留目录由后续重试/手动处理。
                self.clone_task = None;
                if self.active_dialog == Some(DialogState::CloneRepo) {
                    self.active_dialog = None;
                    self.request_overlay_focus_restore();
                }
                self.global_busy_tab = None;
                self.ai_extensions.connection_test.interrupt(encode(messages::TASK_INTERRUPTED, &[]).into());
                self.update_downloading = false;
                self.update_download_done = 0;
                self.update_download_total = 0;
                self.remote_workflow_loading = false;
                self.remote_workflow_downloading = None;
                // 索引任务有带身份的 panic 兜底，其他任务异常不能清除其运行态。
                self.reset_ai_loading_after_panic();
                if !self.is_remote_workspace() {
                    self.status = encode(messages::TASK_FAILED, &[]).into();
                }
                self.notify_toast(
                    AppToastKind::Error,
                    encode(messages::TASK_RESET, &[("message", &message)]),
                    cx,
                );
            }
            UiEvent::AmendPrefillLoaded { tab_id, message } => {
                self.with_tab_context(tab_id, |this| {
                    // 仅当仍处于修补模式且输入框仍为空时填入：期间用户可能
                    // 已关闭开关或手动输入了内容。
                    if this.amend_mode
                        && this.commit_message.value.trim().is_empty()
                        && let Some(message) = message.filter(|m| !m.trim().is_empty())
                    {
                        this.amend_prefill = Some(message.clone());
                        this.commit_message.set_value(message);
                        this.commit_message.caret = 0;
                    }
                });
            }
            UiEvent::WikiLoadProgress {
                tab_id,
                repo_key,
                generation,
                message,
                done,
                total,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let key_matches = this.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if key_matches && this.wiki.accepts_load(generation) {
                        this.wiki.loading_phase = message;
                        this.wiki.loading_done = done;
                        this.wiki.loading_total = total;
                    }
                });
            }
            UiEvent::WikiLoaded {
                tab_id,
                repo_key,
                generation,
                payload,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let key_matches = this.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if !key_matches || !this.wiki.accepts_load(generation) {
                        return;
                    }
                    let data = *payload;
                    this.wiki.loading = false;
                    this.wiki.loaded = true;
                    this.wiki.loading_phase.clear();
                    this.wiki.loading_done = 0;
                    this.wiki.loading_total = 0;
                    this.wiki.error = None;
                    this.wiki.head_commit_oid = data.revision.head.oid.clone();
                    this.wiki.current_branch = data.revision.head.branch.clone();
                    this.wiki.paused_for_git_op = data.revision.head.paused;
                    this.wiki.last_checked = Some(data.revision.clone());
                    this.wiki.revision = Some(data.revision);
                    this.wiki.snapshot = data.snapshot;
                    this.wiki.invalidate_symbol_rows();
                    this.wiki.state = data.state;
                    this.wiki.cluster_graph = Some(data.cluster_graph);
                    this.wiki.catalog_pages = data
                        .pages
                        .iter()
                        .map(|p| khaslana::wiki::store::WikiPageSearchHit {
                            slug: p.slug.clone(),
                            title: p.title.clone(),
                            summary: p.summary.clone(),
                            status: p.status,
                        })
                        .collect();
                    this.wiki.pages = data.pages;
                    if this.wiki.collapsed_symbol_files.is_empty() && data.symbol_tree.len() > 25 {
                        this.wiki.collapsed_symbol_files = data
                            .symbol_tree
                            .iter()
                            .skip(5)
                            .map(|g| g.file_path.clone())
                            .collect();
                    }
                    this.wiki.has_symbol_notes = data.has_symbol_notes;
                    this.wiki.symbol_tree = data.symbol_tree;
                    this.wiki.staleness = data.report.pages;
                    this.wiki.staleness_generation =
                        this.wiki.staleness_generation.wrapping_add(1);
                    this.wiki.branch_mismatch = data.report.branch_mismatch;
                    this.wiki.outline_drift = data.report.outline_drift;
                    this.wiki.markdown_cache = None;
                    if let wiki_view::WikiActiveView::Module(ref slug) = this.wiki.active_view
                        && !this.wiki.pages.is_empty()
                        && !this.wiki.pages.iter().any(|p| &p.slug == slug)
                    {
                        this.wiki.active_view =
                            wiki_view::WikiActiveView::Module(this.wiki.pages[0].slug.clone());
                    }
                    if this.wiki.find_open {
                        this.refresh_wiki_find(false);
                    }
                    if let Some((file, line)) = this.wiki.pending_reverse_lookup.take() {
                        this.apply_wiki_reverse_lookup(file, line);
                    } else if let wiki_view::WikiActiveView::Symbol(qn) = this.wiki.active_view.clone() {
                        this.wiki.symbol_lens = None;
                        this.wiki_open_symbol_lens(qn, false);
                    }
                    if this.wiki.omni_open {
                        this.on_wiki_search_changed();
                    }
                });
            }
            UiEvent::WikiLoadFailed {
                tab_id,
                repo_key,
                generation,
                error,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let key_matches = this.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if key_matches && this.wiki.accepts_load(generation) {
                        this.wiki.loading = false;
                        this.wiki.error = Some(error);
                    }
                });
            }
            UiEvent::WikiOutlinePlanned {
                repo_key,
                job_id,
                state,
                cluster_graph,
                pages,
            } => {
                let job_matches = self
                    .active_wiki_jobs
                    .get(&repo_key)
                    .is_some_and(|j| j.job_id == job_id);
                if !job_matches {
                    return;
                }
                let st = *state;
                let cg = *cluster_graph;
                for tab in self.tabs.iter_mut() {
                    let tab_matches = tab.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if !tab_matches {
                        continue;
                    }
                    tab.wiki.state = Some(st.clone());
                    tab.wiki.cluster_graph = Some(cg.clone());
                    tab.wiki.pages = pages.clone();
                    tab.wiki.invalidate_reads();
                    tab.wiki.staleness.clear();
                    tab.wiki.staleness_generation =
                        tab.wiki.staleness_generation.wrapping_add(1);
                    tab.wiki.branch_mismatch = None;
                    tab.wiki.outline_drift = None;
                    tab.wiki.markdown_cache = None;
                    tab.wiki.loaded = true;
                    tab.wiki.error = None;
                    tab.wiki.active_view = wiki_view::WikiActiveView::Module(
                        pages
                            .first()
                            .map(|p| p.slug.clone())
                            .unwrap_or_else(|| "overview".into()),
                    );
                    tab.wiki.nav_history.clear();
                }
            }
            UiEvent::WikiJobProgress {
                repo_key,
                job_id,
                current_target,
                done,
                total,
                phase_message,
                delta_content,
                reset_preview,
            } => {
                if let Some(job) = self.active_wiki_jobs.get_mut(&repo_key)
                    && job.job_id == job_id
                {
                    if job.current_target != current_target || reset_preview {
                        job.current_target = current_target;
                        job.streaming_preview.clear();
                    }
                    job.done = done;
                    job.total = total;
                    if !phase_message.is_empty() {
                        job.phase_message = phase_message;
                    }
                    if let Some(delta) = delta_content {
                        const MAX_PREVIEW_BYTES: usize = 24 * 1024;
                        if job.streaming_preview.len() < MAX_PREVIEW_BYTES {
                            job.streaming_preview.push_str(&delta);
                        }
                    }
                }
            }
            UiEvent::WikiPageFinished {
                repo_key,
                job_id,
                page,
                glossary,
            } => {
                if let Some(job) = self.active_wiki_jobs.get_mut(&repo_key)
                    && job.job_id == job_id
                {
                    job.streaming_preview.clear();
                } else {
                    return;
                }
                let finished = *page;
                for tab in self.tabs.iter_mut() {
                    let tab_matches = tab.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if !tab_matches {
                        continue;
                    }
                    tab.wiki.invalidate_workspace_load();
                    if let Some(existing) =
                        tab.wiki.pages.iter_mut().find(|p| p.slug == finished.slug)
                    {
                        *existing = finished.clone();
                    } else {
                        tab.wiki.pages.push(finished.clone());
                    }
                    if finished.status == khaslana::wiki::WikiPageStatus::Ready {
                        tab.wiki
                            .staleness
                            .insert(finished.slug.clone(), khaslana::wiki::PageStaleness::Fresh);
                    }
                    if let Some(ref g) = glossary
                        && let Some(ref mut st) = tab.wiki.state
                    {
                        st.glossary_summary = g.clone();
                    }
                    tab.wiki.markdown_cache = None;
                }
            }
            UiEvent::WikiSymbolNoteFinished {
                repo_key,
                job_id,
                note,
            } => {
                if let Some(job) = self.active_wiki_jobs.get_mut(&repo_key)
                    && job.job_id == job_id
                {
                    job.streaming_preview.clear();
                } else {
                    return;
                }
                let finished = *note;
                for tab in self.tabs.iter_mut() {
                    let tab_matches = tab.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if !tab_matches {
                        continue;
                    }
                    tab.wiki.invalidate_workspace_load();
                    tab.wiki.has_symbol_notes = true;
                    tab.wiki.invalidate_symbol_rows();
                    if let Some(ref mut lens) = tab.wiki.symbol_lens
                        && lens.qualified_name == finished.qualified_name
                    {
                        if lens.commit_oid == finished.base_commit_oid {
                            lens.ai_note_staleness = khaslana::wiki::PageStaleness::Fresh;
                        }
                        lens.ai_note = Some(finished.clone());
                        tab.wiki.markdown_cache = None;
                    }
                    for group in &mut tab.wiki.symbol_tree {
                        for sym in &mut group.symbols {
                            if sym.qualified_name == finished.qualified_name {
                                sym.has_ai_note = true;
                            }
                        }
                    }
                }
            }
            UiEvent::WikiJobCompleted { repo_key, job_id, summary, error, cleared } => {
                if !self.active_wiki_jobs.get(&repo_key).is_some_and(|job| job.job_id == job_id) {
                    return;
                }
                self.active_wiki_jobs.remove(&repo_key);
                let tabs: Vec<_> = self.tabs.iter().filter(|tab| tab.repo_path.as_ref().is_some_and(|p| {
                    khaslana::wiki::normalize_repo_path_key(p) == repo_key
                })).map(|t| t.id).collect();
                for tid in tabs {
                    self.with_tab_context(tid, |this| {
                        let reload = this.main_mode == MainMode::Wiki || this.wiki.loaded || this.wiki.loading;
                        if cleared.is_some() {
                            this.wiki.reset_after_clear();
                            this.wiki_find.clear();
                            this.wiki_search.clear();
                        } else {
                            this.wiki.invalidate_reads();
                            this.wiki.recover_stuck_generating_in_memory();
                            this.wiki.revision = None;
                        }
                        if reload {
                            this.ensure_wiki_loaded();
                        } else {
                            this.schedule_wiki_staleness_refresh_if_exists(tid);
                        }
                    });
                }
                if let Some(err) = error {
                    self.notify_error(err, cx);
                } else if let Some(pruned) = cleared {
                    self.notify_toast(AppToastKind::Info, encode(
                        wiki_view::wiki_cleared_toast_message(), &[("pruned", &pruned.to_string())],
                    ), cx);
                } else if let Some(msg) = summary {
                    self.notify_toast(AppToastKind::Info, msg, cx);
                }
            }
            UiEvent::WikiSymbolLensLoaded {
                tab_id,
                repo_key,
                request_id,
                qualified_name,
                result,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let key_matches = this.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    let view_matches = matches!(
                        &this.wiki.active_view,
                        wiki_view::WikiActiveView::Symbol(qn) if qn == &qualified_name
                    );
                    if !key_matches || !view_matches || this.wiki.symbol_lens_request_id != request_id {
                        return;
                    }
                    this.wiki.symbol_lens_loading = false;
                    match result {
                        Ok(lens) => {
                            this.wiki.symbol_lens = Some(*lens);
                            this.wiki.error = None;
                            if this.wiki.find_open {
                                this.refresh_wiki_find(false);
                            }
                        }
                        Err(err) => {
                            this.wiki.symbol_lens = None;
                            this.wiki.error = Some(err);
                        }
                    }
                });
            }
            UiEvent::WikiOmniSearchLoaded {
                tab_id,
                repo_key,
                request_id,
                results,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let key_matches = this.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if !key_matches
                        || this.wiki.omni_request_id != request_id
                        || !this.wiki.omni_open
                        || this.wiki_search.value.trim().is_empty()
                    {
                        return;
                    }
                    this.wiki.omni_loading = false;
                    this.wiki.omni_selected_index = 0;
                    this.wiki.omni_results = *results;
                });
            }
            UiEvent::WikiStalenessUpdated {
                tab_id,
                repo_key,
                generation,
                report,
                revision,
                catalog_pages,
            } => {
                self.with_tab_context(tab_id, |this| {
                    let key_matches = this.repo_path.as_ref().is_some_and(|p| {
                        khaslana::wiki::normalize_repo_path_key(p) == repo_key
                    });
                    if !key_matches || this.wiki.staleness_generation != generation {
                        return;
                    }
                    let r = *report;
                    let changed = this.wiki.revision.as_ref() != Some(&revision);
                    this.wiki.last_checked = Some(revision);
                    if changed && (this.wiki.loaded || this.wiki.loading) {
                        this.wiki.invalidate_reads();
                        this.wiki.revision = None;
                        if this.main_mode == MainMode::Wiki && this.active_wiki_job().is_none() {
                            this.ensure_wiki_loaded();
                        }
                    }
                    this.wiki.staleness = r.pages;
                    this.wiki.branch_mismatch = r.branch_mismatch;
                    this.wiki.outline_drift = r.outline_drift;
                    this.wiki.paused_for_git_op = r.paused_for_git_op;
                    this.wiki.catalog_pages = catalog_pages;
                });
            }
            UiEvent::WikiExported {
                tab_id,
                repo_key,
                result,
            } => {
                let matches_tab = self.tabs.iter().any(|t| {
                    t.id == tab_id
                        && t.repo_path.as_ref().is_some_and(|p| {
                            khaslana::wiki::normalize_repo_path_key(p) == repo_key
                        })
                });
                if !matches_tab {
                    return;
                }
                match result {
                    Ok(summary) => {
                        self.notify_toast(
                            AppToastKind::Info,
                            encode(
                                wiki_view::wiki_export_success_toast_message(),
                                &[
                                    ("pages", &summary.page_count.to_string()),
                                    ("symbols", &summary.symbol_note_count.to_string()),
                                    ("dir", &summary.output_dir.to_string_lossy()),
                                ],
                            ),
                            cx,
                        );
                    }
                    Err(err) => {
                        self.notify_error(err, cx);
                    }
                }
            }
        }
        cx.notify();
    }
}

//! RepositoryView 的生命周期、会话、事件泵与应用级协调。

#[path = "repository_core_resources.rs"]
mod messages;

use crate::*;

/// 创建在关闭确认期间完成后，恢复弹窗的数据已销毁，不能再恢复只有遮罩的弹窗类型。
pub(crate) fn window_close_dialog_to_restore(
    saved: Option<DialogState>,
    has_recovery_dialog: bool,
) -> Option<DialogState> {
    saved.filter(|dialog| *dialog != DialogState::CreateRecoveryBranch || has_recovery_dialog)
}

#[cfg(test)]
#[path = "tests/repository_open.rs"]
mod repository_open_tests;

impl RepositoryView {
    fn new(cx: &mut Context<Self>) -> Self {
        let storage = Self::open_storage();
        let language_preferences = Self::load_languages(&storage.0);
        let ui_language = language_preferences.ui.resolve();
        gpui_kit::component::set_locale(ui_language.kit_locale());
        khaslana::ui_i18n::set_language(ui_language);
        let mut view = Self::from_storage(cx, storage, language_preferences);
        view.workflow_template_dir = workflow_templates_dir();
        #[cfg(windows)]
        match tray::TrayController::new() {
            Ok(tray) => view.tray = Some(tray),
            Err(error) => view.tray_error = Some(error),
        }
        Self::spawn_event_pump(view.rx.clone(), cx);
        Self::spawn_ui_tick(view.tx.clone());
        view
    }

    // 将桌面启动副作用留在 new，允许在独立存储和事件队列上验证仓库操作。
    fn from_storage(
        cx: &mut Context<Self>,
        (storage, storage_status, storage_error): (
            Arc<khaslana::AppStorage>,
            Option<String>,
            Option<String>,
        ),
        language_preferences: khaslana::language::LanguagePreferences,
    ) -> Self {
        let (tx, rx) = async_channel::unbounded();
        let credential_store = Arc::new(KeyringCredentialStore::with_storage(storage.clone()));
        let ai_settings = Self::load_ai_provider_settings(&storage);
        let (wiki_ai_preferences, wiki_ai_form) = ai_settings_page::wiki::WikiSettingsForm::load(&storage);
        let remote_credential_bindings =
            Arc::new(Mutex::new(Self::load_remote_credential_bindings(&storage)));
        let proxy_settings = Self::load_proxy_settings(&storage);
        let external_merge_settings = Self::load_external_merge_settings(&storage);
        let ui_language = language_preferences.ui.resolve();
        let theme_mode = Self::load_theme_mode(&storage);
        let theme_accent = Self::load_theme_accent(&storage);
        let layout_preferences = Self::load_layout_preferences(&storage);
        let proxy_custom = proxy_settings.custom.normalized();
        let tasks = TaskExecutor::new(tx.clone());

        Self {
            tx,
            rx,
            tasks,
            #[cfg(windows)]
            explorer_menu: Default::default(),
            #[cfg(windows)]
            directory_requests: Default::default(),
            storage: storage.clone(),
            credential_store,
            remote_credential_bindings,
            credential_records: Vec::new(),
            ssh_ui: repository_ssh_ui::SshUiState::new(cx),
            device_dialog: device_dialog::DeviceDialogState::new(cx),
            remote_workspaces: repository_remote::RemoteWorkspaces::load(&storage),
            workflow_templates: Vec::new(),
            workflow_templates_request_id: 0,
            workflow_template_dir: None,
            remote_workflow_loading: false,
            remote_workflow_catalog_request_id: 0,
            remote_workflow_catalog: Vec::new(),
            remote_workflow_error: None,
            remote_workflow_downloading: None,
            browser_runtime_request_id: 0,
            browser_runtime_downloading: false,
            browser_runtime_notice: None,
            browser_runtime_origin: None,
            browser_runtime_resume: None,
            workflow_editor: None,
            pending_workflow_edit: None,
            workflow_template_context_menu: None,
            diff_encoding_preferences: Self::load_diff_encoding_preferences(&storage),
            diff_cache: RefCell::new(LruCache::new(
                NonZeroUsize::new(DIFF_CACHE_CAPACITY)
                    .expect("diff cache capacity must be nonzero"),
            )),
            proxy_settings: proxy_settings.clone(),
            theme_mode,
            language_preferences,
            ui_language,
            ui_language_select: None,
            prompt_language_select: None,
            language_select_locale: None,
            theme_accent,
            tabs: Vec::new(),
            active_tab: None,
            global_busy_tab: None,
            next_tab_id: 1,
            fallback_tab: {
                let mut tab = RepoTabState::new(RepoTabId(0), None, TextFieldState::localized(cx, messages::COMMIT_MESSAGE));
                if let Some(status) = storage_status {
                    tab.status = status;
                    tab.last_error = storage_error;
                }
                tab
            },
            restoring_session: false,
            // 布局偏好：启动时从 layout_preferences 恢复（空库回默认常量），
            // 宽度按 MIN/MAX 钳制——防手改 DB 或常量演进导致越界布局。
            context_navigator_preferences: ContextNavigatorPreferences {
                visible: layout_preferences.navigator_visible.unwrap_or(true),
            },
            sidebar_width: layout_preferences
                .sidebar_width
                .map(|width| width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH))
                .unwrap_or(DEFAULT_SIDEBAR_WIDTH),
            changes_width: layout_preferences
                .changes_width
                .map(|width| width.clamp(MIN_COLUMN_WIDTH, MAX_COLUMN_WIDTH))
                .unwrap_or(DEFAULT_CHANGES_WIDTH),
            workflow_templates_width: layout_preferences
                .workflow_templates_width
                .map(|width| {
                    width.clamp(MIN_WORKFLOW_TEMPLATES_WIDTH, MAX_WORKFLOW_TEMPLATES_WIDTH)
                })
                .unwrap_or(DEFAULT_WORKFLOW_TEMPLATES_WIDTH),
            history_files_width: layout_preferences
                .history_files_width
                .map(|width| width.clamp(MIN_HISTORY_FILES_WIDTH, MAX_HISTORY_FILES_WIDTH))
                .unwrap_or(DEFAULT_HISTORY_FILES_WIDTH),
            history_inspector_files_width: layout_preferences
                .history_inspector_files_width
                .map(|width| {
                    width.clamp(
                        MIN_HISTORY_INSPECTOR_FILES_WIDTH,
                        MAX_HISTORY_INSPECTOR_FILES_WIDTH,
                    )
                })
                .unwrap_or(DEFAULT_HISTORY_INSPECTOR_FILES_WIDTH),
            history_details_height: layout_preferences
                .history_details_height
                .map(|height| height.clamp(MIN_HISTORY_DETAILS_HEIGHT, MAX_HISTORY_DETAILS_HEIGHT)),
            history_inspector_height: layout_preferences
                .history_inspector_height
                .map(|height| {
                    height.clamp(MIN_HISTORY_INSPECTOR_HEIGHT, MAX_HISTORY_INSPECTOR_HEIGHT)
                })
                .unwrap_or(DEFAULT_HISTORY_INSPECTOR_HEIGHT),
            history_details_collapsed: layout_preferences.history_details_collapsed,
            worktree_tree_view: layout_preferences.worktree_tree_view,
            history_details_top_hint: Arc::new(Cell::new(0.0)),
            browse_tree_width: layout_preferences
                .browse_tree_width
                .map(|width| width.clamp(MIN_BROWSE_TREE_WIDTH, MAX_BROWSE_TREE_WIDTH))
                .unwrap_or(DEFAULT_BROWSE_TREE_WIDTH),
            history_graph_width: layout_preferences
                .history_graph_width
                .map(|width| width.clamp(MIN_HISTORY_GRAPH_WIDTH, MAX_HISTORY_GRAPH_WIDTH))
                .unwrap_or(DEFAULT_HISTORY_GRAPH_WIDTH),
            wiki_left_width: layout_preferences
                .wiki_left_width
                .map(|width| width.clamp(MIN_WIKI_LEFT_WIDTH, MAX_WIKI_LEFT_WIDTH))
                .unwrap_or(DEFAULT_WIKI_LEFT_WIDTH),
            wiki_right_width: layout_preferences
                .wiki_right_width
                .map(|width| width.clamp(MIN_WIKI_RIGHT_WIDTH, MAX_WIKI_RIGHT_WIDTH))
                .unwrap_or(DEFAULT_WIKI_RIGHT_WIDTH),
            resizing_sidebar_width: None,
            resizing_changes_width: None,
            resizing_workflow_templates_width: None,
            resizing_history_files_width: None,
            resizing_history_inspector_files_width: None,
            resizing_history_details_height: None,
            resizing_history_inspector_height: None,
            resizing_browse_tree_width: None,
            resizing_history_graph_width: None,
            resizing_wiki_left_width: None,
            resizing_wiki_right_width: None,
            scroll_handles: RefCell::new(HashMap::new()),
            uniform_scroll_handles: RefCell::new(HashMap::new()),
            widest_diff_row_cache: RefCell::new(WidestDiffRowCache::default()),
            scrollbar_drag: None,
            pending_credential: None,
            pending_credentials: VecDeque::new(),
            repository_load_queue: VecDeque::new(),
            active_repository_loads: 0,
            feedbacks: VecDeque::new(),
            next_feedback_id: 0,
            progress_phase: 0,
            active_dialog: None,
            settings_center: None,
            settings_center_generation: 0,
            shortcut_bindings: Self::load_shortcut_bindings(&storage),
            workflow_shortcut_bindings: Self::load_workflow_shortcut_bindings(&storage),
            recording_shortcut: None,
            shell_focus: cx.focus_handle(),
            settings_center_focus: cx.focus_handle(),
            workflow_shortcut_binding_focus: cx.focus_handle(),
            dialog_focus: cx.focus_handle(),
            ai_thinking_focus: cx.focus_handle(),
            credential_prompt_focus: cx.focus_handle(),
            code_palette_focus: cx.focus_handle(),
            review_history_focus: cx.focus_handle(),
            context_menu_focus: cx.focus_handle().tab_stop(true),
            overlay_focus_return: OverlayFocusReturn::default(),
            context_menu_keyboard: RefCell::new(ContextMenuKeyboard::default()),
            dialog_before_window_close: None,
            exit_requested: false,
            #[cfg(windows)]
            tray: None,
            #[cfg(windows)]
            tray_error: None,
            #[cfg(windows)]
            main_window: None,
            #[cfg(windows)]
            taskbar: None,
            branch_context_menu: None,
            remote_context_menu: None,
            change_context_menu: None,
            file_path_context_menu: None,
            credential_context_menu: None,
            tag_context_menu: None,
            stash_context_menu: None,
            commit_context_menu: None,
            encoding_menu_target: None,
            encoding_menu_closed_by_capture: None,
            commit_graph_branch_menu_closed_by_capture: false,
            repo_switcher_menu: None,
            context_navigator_overlay_open: false,
            repo_switcher_anchor: None,
            repo_switcher_recent: Vec::new(),
            repo_switcher_search: TextFieldState::localized(cx, messages::SEARCH_REPOSITORIES),
            commit_graph_search: TextFieldState::localized(cx, messages::SEARCH_COMMITS_AUTHORS_SHA),
            commit_graph_branch_search: TextFieldState::localized(cx, messages::SEARCH_BRANCHES),
            browse_file_search: TextFieldState::localized(cx, messages::SEARCH_BRANCH_FILES),
            browse_code_search: TextFieldState::localized(cx, messages::SEARCH_IN_FILE),
            code_selection: ui::code_selection::CodeSelectionState::default(),
            save_credential: false,
            credential_scope: CredentialScope::RemoteUrl,
            credential_form_mode: CredentialFormMode::Https,
            credential_use_ssh_agent: false,
            ssh_credential_discovery: SshCredentialDiscoveryState::default(),
            oauth_login_flow: OAuthLoginFlowState::default(),
            pending_gitee_refresh_record: None,
            clone_url: TextFieldState::localized(cx, messages::REMOTE_REPOSITORY_URL),
            clone_path: TextFieldState::localized(cx, messages::PARENT_FOLDER_FOR_CLONING),
            clone_recursive_submodules: default_clone_recursive_submodules(),
            clone_task: None,
            next_clone_task_id: 1,
            branch_name: TextFieldState::localized(cx, messages::NEW_BRANCH_NAME),
            create_branch_checkout: true,
            create_branch_base: None,
            branch_rename: TextFieldState::localized(cx, messages::RENAME_TO),
            stash_message: TextFieldState::localized(cx, messages::STASH_MESSAGE_OPTIONAL),
            tag_name: TextFieldState::localized(cx, messages::TAG_NAME_E_G_V1),
            tag_message: TextFieldState::localized(cx, messages::TAG_ANNOTATION_OPTIONAL),
            tag_annotated: true,
            tag_push_remote: None,
            stash_include_untracked: false,
            stash_keep_index: false,
            credential_username: TextFieldState::localized(cx, messages::USERNAME),
            credential_secret: TextFieldState::localized(cx, messages::PASSWORD_OR_PAT).secret(),
            credential_key_path: TextFieldState::localized(cx, messages::SSH_PRIVATE_KEY_PATH),
            credential_passphrase: TextFieldState::localized(cx, messages::SSH_PASSPHRASE).secret(),

            credential_remote_url: TextFieldState::localized(cx, messages::REMOTE_URL),
            credential_test_url: TextFieldState::localized(cx, messages::TEST_URL),
            credential_test_error: None,
            credential_display_name: TextFieldState::localized(cx, messages::CREDENTIAL_NAME_OPTIONAL),
            conflict_editor: TextFieldState::localized(cx, messages::CONFLICT_RESULT),
            remote_name: TextFieldState::localized(cx, messages::REMOTE_NAME),
            remote_url: TextFieldState::localized(cx, messages::REMOTE_URL_2),
            remote_credential_policy: RemoteCredentialPolicy::AutoMatch,
            remote_branch_name: TextFieldState::localized(cx, messages::REMOTE_BRANCH),
            remote_branch_search: TextFieldState::localized(cx, messages::SEARCH_REMOTE_BRANCHES),
            sidebar_local_branch_search: TextFieldState::localized(cx, messages::SEARCH_LOCAL_BRANCHES),
            sidebar_remote_branch_search: TextFieldState::localized(cx, messages::SEARCH_REMOTE_BRANCHES),
            sidebar_local_branch_search_open: false,
            sidebar_remote_branch_search_open: false,
            remote_branch_operation: RemoteBranchOperationState::default(),
            proxy_mode: proxy_settings.mode,
            external_merge_enabled_form: external_merge_settings.enabled,
            external_merge_auto_open_form: external_merge_settings.auto_open_intellij,
            external_merge_settings: external_merge_settings.clone(),
            ai_enabled_form: ai_settings.enabled,
            ai_api_type_form: ai_settings.api_type,
            ai_api_type_select: None,
            ai_advanced_expanded: false,
            ai_extensions: ai_extensions_view::AiExtensionsUiState::new(cx),
            wiki_ai_preferences,
            wiki_ai_form,
            ai_base_url: TextFieldState::localized(cx, messages::BASE_URL_E_G_HTTPS_API_OPENAI_COM_V1),
            ai_api_key: TextFieldState::new(cx, "API Key").secret(),
            ai_model: TextFieldState::localized(cx, messages::MODEL_NAME_E_G_GPT_O_MINI),
            ai_temperature: TextFieldState::localized(cx, messages::TEMPERATURE_E_G).with_value(ai_settings.temperature.to_string()),
            ai_max_tokens: TextFieldState::localized(cx, messages::MAXIMUM_OUTPUT_TOKENS_E_G).with_value(ai_settings.max_tokens.to_string()),
            ai_request_timeout: TextFieldState::localized(cx, messages::REQUEST_TIMEOUT_IN_SECONDS_E_G).with_value(ai_settings.request_timeout_secs.to_string()),
            ai_reasoning_effort: TextFieldState::localized(cx, messages::OPTIONAL_E_G_LOW_MEDIUM_HIGH).with_value(ai_settings.reasoning_effort.clone().unwrap_or_default()),
            ai_settings,
            external_merge_intellij_path: TextFieldState::localized(cx, messages::INTELLIJ_IDEA_PATH_OPTIONAL)
                .with_value(external_merge_settings.normalized_intellij_path()),
            external_merge_detection: None,
            ai_commit_loading: false,
            ai_review: None,
            ai_review_loading: false,
            ai_review_steps: Vec::new(),
            ai_review_progress: None,
            ai_review_step_expanded: BTreeSet::new(),
            ai_review_live_reasoning: String::new(),
            ai_review_live_content: String::new(),
            ai_review_expanded: false,
            ai_review_next_generation: 1,
            ai_review_active_generation: None,
            ai_review_running_tasks: 0,
            ai_review_cancel: None,
            ai_review_loaded_label: None,
            ai_review_history: None,
            conflict_editors: Vec::new(),
            ai_conflict_loading: false,
            ai_thinking_overlay: None,
            ai_thinking_task: None,
            next_ai_thinking_task_id: 1,
            ai_thinking_follow_state: std::rc::Rc::new(AiThinkingFollowState {
                last_key: std::cell::Cell::new((usize::MAX, usize::MAX)),
            }),
            code_index_task: None,
            code_index_queue: Default::default(),
            code_index_stats: HashMap::new(),
            code_index_stats_requests: HashMap::new(),
            code_index_filter: TextFieldState::localized(cx, messages::FILTER_BY_NAME_OR_PATH),
            ai_settings_category_search: TextFieldState::localized(cx, messages::SEARCH_SETTINGS_CATEGORIES),
            code_index_list_entries: Vec::new(),
            code_index_progress_done: 0,
            code_index_progress_total: 0,
            code_index_progress_message: String::new(),
            code_search_palette: None,
            code_search_request_seq: 0,
            code_palette_search: TextFieldState::localized(cx, messages::ENTER_A_BRANCH_FEATURE_OR_SETTING_NAME),
            code_index_enabled_cache: {
                let mut cache = std::collections::HashSet::new();
                if let Ok(prefs) = storage.load_code_index_preferences() {
                    cache.extend(
                        prefs
                            .repositories
                            .into_iter()
                            .filter(|(_, enabled)| *enabled)
                            .map(|(repo, _)| repo),
                    );
                }
                cache
            },
            // ── 更新状态 ──
            update_preferences: Self::load_update_preferences(&storage),
            update_checking: false,
            next_periodic_update_check: Instant::now() + PERIODIC_UPDATE_CHECK_INTERVAL,
            update_downloading: false,
            available_update: None,
            update_download_progress: None,
            update_download_done: 0,
            update_download_total: 0,
            update_error: None,
            staging_dir_for_install: None,
            active_wiki_jobs: HashMap::new(),
            wiki_job_seq: 0,
            wiki_entry: Default::default(),
            proxy_http_url: TextFieldState::localized(cx, messages::HTTP_PROXY_URL)
                .with_value(proxy_custom.http_proxy),
            proxy_https_url: TextFieldState::localized(cx, messages::HTTPS_PROXY_URL)
                .with_value(proxy_custom.https_proxy),
            proxy_socks5_url: TextFieldState::localized(cx, messages::SOCKS5_PROXY_URL)
                .with_value(proxy_custom.socks5_proxy),
            proxy_exclusions: TextFieldState::localized(cx, messages::PROXY_EXCLUSIONS)
                .with_value(proxy_settings.exclusions.clone()),
            git_config_ui: crate::git_config_view::GitConfigUiState::new(cx),
            // Kit 输入宿主按需创建（见 `ui::fields`）。
            kit_fields: Vec::new(),
        }
    }

    fn spawn_ui_tick(tx: Sender<UiEvent>) {
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(420));
                if tx.try_send(UiEvent::UiTick).is_err() {
                    break;
                }
            }
        });
    }

    pub(crate) fn new_with_session(cx: &mut Context<Self>) -> Self {
        let mut view = Self::new(cx);
        view.restore_session();
        // 分支右键菜单需要在首次进入工作流页之前就能列出模板。
        view.refresh_workflow_templates();
        // 启动时自动检查更新（Startup：结果不弹气泡，仅状态栏；
        // 发现新版本仍会弹窗——既有行为不变）
        if view.update_preferences.auto_check {
            view.start_update_check(UpdateCheckTrigger::Startup);
        }
        // 老用户首次进入便携版本时，提示把数据从 C 盘迁移到程序同级目录。
        view.maybe_prompt_portable_migration();
        // exe 位于临时/聊天软件接收/下载目录时，提示移动程序到安全目录。
        view.maybe_prompt_exe_relocation();
        view
    }

    /// 检测当前是否需要提供「迁移到便携目录」入口。
    /// 仅当应用当前仍在旧目录（C 盘）运行、且未在排队待迁移时返回真；
    /// 一旦已切换到便携目录（新机器或迁移完成后），即返回假，设置中心入口随之隐藏。
    /// 不检查「不再提示」标记：即使用户曾选择保持现状，仍可从设置中心手动触发迁移。
    pub(crate) fn portable_migration_available(&self) -> bool {
        let (Some(active), Some(portable)) = (
            khaslana::default_database_path(),
            khaslana::portable_database_path(),
        ) else {
            return false;
        };
        // 当前已启用便携目录（新机器或已完成迁移）→ 无需迁移入口。
        if active == portable {
            return false;
        }
        // 已排队待迁移（下次启动搬运）→ 不重复显示。
        if khaslana::portable_pending_marker().is_some_and(|p| p.exists()) {
            return false;
        }
        // 当前激活路径（旧目录）的库确实存在 → 可迁移。
        active.exists()
    }

    /// 检测是否应提示用户把数据从旧目录（C 盘）迁移到便携目录。
    fn maybe_prompt_portable_migration(&mut self) {
        if !self.portable_migration_available() {
            return;
        }
        if self.storage.portable_migration_dismissed() {
            return;
        }
        self.active_dialog = Some(DialogState::PortableMigrationPrompt);
    }

    /// 用户确认迁移：写入待迁移标记后重启应用，下次启动在打开数据库前完成搬运。
    pub(crate) fn confirm_portable_migration(&mut self) {
        let _ = self
            .storage
            .set_meta_value("pending_portable_migration", "1");
        if let Some(marker) = khaslana::portable_pending_marker() {
            if let Some(parent) = marker.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&marker, []);
        }
        self.active_dialog = None;
        self.relaunch_app();
    }

    /// 用户保持现状：永久忽略便携迁移提示。
    pub(crate) fn dismiss_portable_migration(&mut self) {
        let _ = self.storage.mark_portable_migration_dismissed();
        self.active_dialog = None;
    }

    fn relaunch_app(&mut self) {
        let result = std::env::current_exe().and_then(|exe| {
            #[cfg(windows)]
            return system::launch::restart(&exe, &self.directory_requests.pending_paths());
            #[cfg(not(windows))]
            std::process::Command::new(exe).spawn().map(|_| ())
        });
        match result {
            Ok(()) => std::process::exit(0),
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    // ── 程序位置风险搬迁（exe 位于临时/聊天软件接收/下载目录） ──

    /// 当前是否应提供「移动程序到安全目录」入口。
    /// dismiss 标记只抑制启动弹窗，不影响设置中心手动入口。
    pub(crate) fn exe_relocation_available(&self) -> bool {
        if khaslana::current_exe_location_risk() == khaslana::ExeLocationRisk::Safe {
            return false;
        }
        // 已排队待搬迁 → 不重复提示。
        if khaslana::exe_relocation_pending_marker().is_some_and(|marker| marker.exists()) {
            return false;
        }
        true
    }

    /// 检测是否应提示用户把程序（连同数据）移出风险目录。
    fn maybe_prompt_exe_relocation(&mut self) {
        if !self.exe_relocation_available() {
            return;
        }
        if self.storage.exe_relocation_dismissed() {
            return;
        }
        // 便携迁移提示优先；两者都满足时本轮只弹一个，位置风险下一轮再提示。
        if self.active_dialog.is_some() {
            return;
        }
        self.active_dialog = Some(DialogState::ExeRelocationPrompt);
    }

    /// 用户确认搬迁：写入待搬迁标记（固定目录下）后重启，
    /// 下次启动最早期把程序与数据搬到安全目录并从新位置运行。
    pub(crate) fn confirm_exe_relocation(&mut self) {
        self.active_dialog = None;
        let Some(target) = khaslana::exe_relocation_target_dir() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::CANNOT_LOCATE_THE_RELOCATION_DESTINATION, &[]));
            return;
        };
        if let Err(err) = khaslana::request_exe_relocation(&target) {
            self.last_error = Some(err.to_string());
            return;
        }
        self.relaunch_app();
    }

    /// 用户保持现状：永久忽略程序位置风险提示（数据本身已受解析规则保护）。
    pub(crate) fn dismiss_exe_relocation(&mut self) {
        let _ = self.storage.mark_exe_relocation_dismissed();
        self.active_dialog = None;
    }

    pub(crate) fn scroll_handle(&self, id: &'static str) -> ScrollHandle {
        let scoped_id = self
            .active_tab
            .map(|tab_id| format!("tab-{}:{id}", tab_id.0))
            .unwrap_or_else(|| format!("global:{id}"));
        self.scroll_handles
            .borrow_mut()
            .entry(scoped_id)
            .or_default()
            .clone()
    }

    pub(crate) fn scroll_local_branch_to_current(&self) {
        // 分组标题钉住后，本地分支是独立虚拟列表：在过滤后的条目模型里定位
        // HEAD 行号，交给该列表的滚动目标机制。分组折叠时不渲染列表，跳过定位。
        let Some(snapshot) = self.snapshot.as_ref() else {
            return;
        };
        if !self
            .sidebar_sections
            .is_expanded(SidebarSection::LocalBranches)
        {
            return;
        }
        let Some(head_branch_index) = snapshot
            .branches
            .iter()
            .position(|branch| branch.kind == BranchKind::Local && branch.is_head)
        else {
            return;
        };
        let local_query = if self.sidebar_local_branch_search_open {
            self.sidebar_local_branch_search.value.trim()
        } else {
            ""
        };
        let entries = sidebar_view::sidebar_local_branch_entries(&snapshot.branches, local_query);
        let Some(row) = entries.iter().position(|item| {
            matches!(item, sidebar_view::SidebarNavItem::Branch(index) if *index == head_branch_index)
        }) else {
            return;
        };
        self.uniform_scroll_handle(sidebar_view::sidebar_section_scroll_id(
            SidebarSection::LocalBranches,
        ))
        .scroll_to_item(row, ScrollStrategy::Center);
    }

    pub(crate) fn uniform_scroll_handle(&self, id: &'static str) -> UniformListScrollHandle {
        let scoped_id = self
            .active_tab
            .map(|tab_id| format!("tab-{}:{id}", tab_id.0))
            .unwrap_or_else(|| format!("global:{id}"));
        self.uniform_scroll_handles
            .borrow_mut()
            .entry(scoped_id)
            .or_insert_with(UniformListScrollHandle::new)
            .clone()
    }

    pub(crate) fn reset_uniform_scroll(&self, id: &'static str) {
        let handle = self.uniform_scroll_handle(id);
        handle
            .0
            .borrow_mut()
            .base_handle
            .set_offset(point(px(0.0), px(0.0)));
    }

    pub(crate) fn active_tab_id(&self) -> Option<RepoTabId> {
        self.active_tab
    }

    pub(crate) fn active_tab(&self) -> Option<&RepoTabState> {
        let id = self.active_tab?;
        self.tabs.iter().find(|tab| tab.id == id)
    }

    pub(crate) fn tab_mut(&mut self, tab_id: RepoTabId) -> Option<&mut RepoTabState> {
        self.tabs.iter_mut().find(|tab| tab.id == tab_id)
    }

    pub(crate) fn tab(&self, tab_id: RepoTabId) -> Option<&RepoTabState> {
        self.tabs.iter().find(|tab| tab.id == tab_id)
    }

    pub(crate) fn ensure_tab_for_path(&mut self, path: PathBuf) -> RepoTabId {
        // 记录切换前的主模式：打开/切换仓库保持「当前区域」不变
        //（主模式跟随；专用页面绑定 per-repo 状态不继承）。
        let previous_mode = self.current_tab_main_mode();
        let key = normalize_repo_path(&path);
        let existing_id = self
            .tabs
            .iter()
            .find(|tab| tab.path_key().as_deref() == Some(key.as_str()))
            .map(|tab| tab.id);
        if let Some(id) = existing_id {
            if let Some(tab) = self.tab_mut(id) {
                tab.last_active_at = now_epoch_secs();
            }
            self.active_tab = Some(id);
            self.inherit_main_mode(previous_mode);
            self.save_session();
            return id;
        }

        let id = RepoTabId(self.next_tab_id);
        self.next_tab_id = self.next_tab_id.wrapping_add(1).max(1);
        let commit_message = self.fallback_tab.commit_message.empty_sibling();
        self.tabs.push(RepoTabState::new(id, Some(path), commit_message));
        self.active_tab = Some(id);
        self.inherit_main_mode(previous_mode);
        self.save_session();
        id
    }

    pub(crate) fn activate_tab(&mut self, tab_id: RepoTabId) {
        if self.active_tab == Some(tab_id) || self.tab(tab_id).is_none() {
            return;
        }
        self.cancel_wiki_entry();
        let previous_mode = self.current_tab_main_mode();
        if self.active_dialog == Some(DialogState::SubmoduleManager) {
            self.close_dialog();
        }
        self.close_popups();
        self.code_selection.clear();
        if let Some(active) = self.active_tab
            && let Some(tab) = self.tab_mut(active)
        {
            tab.release_large_diff_caches();
            tab.submodule_dialog.invalidate();
        }
        self.active_tab = Some(tab_id);
        if let Some(tab) = self.tab_mut(tab_id) {
            tab.last_active_at = now_epoch_secs();
            // 记录最近打开时间，供仓库切换下拉排序。
            match tab.location() {
                Some(WorkspaceLocation::Local(path)) => { let _ = self.storage.upsert_recent_repo(&path); }
                Some(WorkspaceLocation::Remote(location)) => { let _ = self.storage.upsert_remote_recent(&location); }
                None => {}
            }
        }
        // 切换仓库保持当前区域：主模式（工作区/提交记录/工作流/图谱）跟随切换
        // 带过去；专用页面（追溯/浏览/冲突等）不继承，落回目标 tab 自身模式。
        self.inherit_main_mode(previous_mode);
        if !self.is_remote_workspace() {
            self.ensure_history_loaded();
        }
        self.sync_conflict_mode_with_snapshot();
        self.save_session();
        // 离线标签只在明确请求重连时发起认证。
        if !self.is_remote_workspace() || (!self.remote_workspace_offline() && !self.busy) {
            self.refresh();
        }
        // Git 配置页打开时，仓库级配置随活动仓库切换重新加载（不污染其他仓库）。
        if self.settings_center == Some(SettingsCategory::GitConfig) {
            self.reload_git_config();
        }
    }

    /// 当前激活 tab 的主模式（无激活 tab 时 None）。
    pub(crate) fn current_tab_main_mode(&self) -> Option<MainMode> {
        self.active_tab
            .and_then(|id| self.tab(id))
            .map(|tab| tab.main_mode)
    }

    /// 主模式继承：切换/打开/克隆仓库时把切换前所在的主页面写到新激活的 tab。
    /// 专用模式（Conflict/Stash/Browse/Blame）绑定 per-repo 状态，不继承。
    /// 必须在 `active_tab` 已指向目标 tab 之后调用（经 Deref 写入该 tab）。
    pub(crate) fn inherit_main_mode(&mut self, previous: Option<MainMode>) {
        if let Some(mode) = inheritable_main_mode(previous) {
            self.main_mode = if self.is_remote_workspace() && !matches!(mode, MainMode::Worktree | MainMode::History) {
                MainMode::Worktree
            } else {
                mode
            };
        }
    }

    pub(crate) fn close_tab(&mut self, tab_id: RepoTabId) {
        self.close_tab_inner(tab_id, true);
    }

    // 移除设备的后台结果可能在新弹窗打开后才到达，只回收原设备的标签资源。
    pub(crate) fn close_removed_device_tab(&mut self, tab_id: RepoTabId) {
        self.close_tab_inner(tab_id, false);
    }

    fn close_tab_inner(&mut self, tab_id: RepoTabId, dismiss_popups: bool) {
        if self.wiki_entry.involves(tab_id) { self.cancel_wiki_entry(); }
        let Some(index) = self.tabs.iter().position(|tab| tab.id == tab_id) else {
            return;
        };
        if self.remote_write_in_progress(tab_id) {
            self.last_error = Some(ui_encode(messages::AN_OPERATION_IS_RUNNING, &[]));
            return;
        }
        self.cancel_ssh_host_operations_for_tab(tab_id);
        self.tabs[index].recovery.cancel_tasks();
        if let Some(run) = self.tabs[index].workflow_state.active_run.as_ref() {
            run.control.cancel();
        }
        if self.active_tab == Some(tab_id)
            && self.active_dialog == Some(DialogState::SubmoduleManager)
        {
            self.close_dialog();
        }
        if dismiss_popups {
            self.close_popups();
        }
        self.tabs.remove(index);
        // 清理该 tab 的滚动句柄：句柄按 `tab-{id}:` 前缀入表，不随 tab 关闭
        // 移除会长期缓慢积累（频繁开合仓库时无上限）。
        {
            let prefix = format!("tab-{}:", tab_id.0);
            self.scroll_handles
                .borrow_mut()
                .retain(|key, _| !key.starts_with(&prefix));
            self.uniform_scroll_handles
                .borrow_mut()
                .retain(|key, _| !key.starts_with(&prefix));
        }
        let mut retained = VecDeque::new();
        while let Some(pending) = self.pending_credentials.pop_front() {
            if pending.tab_id == Some(tab_id) {
                send_credential_response(&pending, Ok(None));
            } else {
                retained.push_back(pending);
            }
        }
        self.pending_credentials = retained;
        self.repository_load_queue
            .retain(|request| request.tab_id != tab_id);
        if self
            .pending_credential
            .as_ref()
            .and_then(|pending| pending.tab_id)
            == Some(tab_id)
        {
            if let Some(pending) = self.pending_credential.as_ref() {
                send_credential_response(pending, Ok(None));
            }
            self.show_next_credential_request();
        }
        if self.active_tab == Some(tab_id) {
            self.active_tab = self
                .tabs
                .get(index)
                .or_else(|| index.checked_sub(1).and_then(|prev| self.tabs.get(prev)))
                .map(|tab| tab.id);
        }
        // Git 配置页打开时，关闭仓库后重新加载（Local 无仓库会自动回落 Global）。
        if self.settings_center == Some(SettingsCategory::GitConfig) {
            self.reload_git_config();
        }
        self.save_session();
    }

    fn open_storage() -> (Arc<khaslana::AppStorage>, Option<String>, Option<String>) {
        match khaslana::AppStorage::open_default() {
            Ok(storage) => (Arc::new(storage), None, None),
            Err(first_err) => {
                tracing::warn!("local config database open failed, recreating: {first_err}");
                match khaslana::AppStorage::recreate_default_after_failure() {
                    Ok(storage) => (
                        Arc::new(storage),
                        Some(khaslana::ui_i18n::encode(messages::LOCAL_CONFIGURATION_DATABASE_RECREATED, &[])),
                        Some(khaslana::ui_i18n::encode(messages::COULD_NOT_OPEN_THE_ORIGINAL_DATABASE_CREATED_AN_EMPTY_DATABASE, &[("first_err", &(first_err).to_string())])),
                    ),
                    Err(second_err) => {
                        tracing::warn!(
                            "local config database recreate failed, using memory database: {second_err}"
                        );
                        let storage =
                            khaslana::AppStorage::open_in_memory().unwrap_or_else(|err| {
                                panic!("无法创建临时配置数据库：{err}");
                            });
                        (
                            Arc::new(storage),
                            Some(khaslana::ui_i18n::encode(messages::USING_A_TEMPORARY_CONFIGURATION_DATABASE, &[])),
                            Some(khaslana::ui_i18n::encode(messages::LOCAL_CONFIGURATION_DATABASE_UNAVAILABLE, &[("second_err", &(second_err).to_string())])),
                        )
                    }
                }
            }
        }
    }

    fn load_session_state(&self) -> Option<WorkspaceSession> {
        match self.storage.load_workspace_session() {
            Ok(state) => state,
            Err(err) => {
                tracing::warn!("session load skipped: {err}");
                None
            }
        }
    }

    fn load_diff_encoding_preferences(storage: &khaslana::AppStorage) -> DiffEncodingPreferences {
        storage
            .load_diff_encoding_preferences()
            .inspect_err(|err| tracing::warn!("diff encoding preferences load skipped: {err}"))
            .unwrap_or_default()
    }

    fn load_remote_credential_bindings(storage: &khaslana::AppStorage) -> RemoteCredentialBindings {
        storage
            .load_remote_credential_bindings()
            .inspect_err(|err| tracing::warn!("remote credential bindings load skipped: {err}"))
            .unwrap_or_default()
    }

    fn load_proxy_settings(storage: &khaslana::AppStorage) -> NetworkProxySettings {
        storage.load_proxy_settings().unwrap_or_else(|_| {
            tracing::warn!("network proxy settings unavailable");
            NetworkProxySettings { mode: NetworkProxyMode::Unavailable, ..Default::default() }
        })
    }

    fn load_ai_provider_settings(storage: &khaslana::AppStorage) -> AiProviderSettings {
        storage
            .load_ai_provider_settings()
            .inspect_err(|err| tracing::warn!("ai provider settings load skipped: {err}"))
            .unwrap_or_default()
    }

    fn load_external_merge_settings(storage: &khaslana::AppStorage) -> ExternalMergeSettings {
        storage
            .load_external_merge_settings()
            .inspect_err(|err| tracing::warn!("external merge settings load skipped: {err}"))
            .unwrap_or_default()
    }

    fn load_update_preferences(storage: &khaslana::AppStorage) -> UpdatePreferences {
        storage
            .load_update_preferences()
            .inspect_err(|err| tracing::warn!("update preferences load skipped: {err}"))
            .unwrap_or_default()
    }

    /// 加载快捷键绑定；存储为空或出错时回退全部默认值。
    pub(crate) fn load_shortcut_bindings(storage: &khaslana::AppStorage) -> ShortcutBindings {
        let stored = storage
            .load_shortcut_bindings()
            .inspect_err(|err| tracing::warn!("shortcut bindings load skipped: {err}"))
            .unwrap_or_default();
        // 合并：存储的绑定优先，缺失的动作用默认值补齐，保证新动作一定有快捷键。
        let mut result = default_shortcut_bindings();
        for (id, keystroke) in stored.bindings {
            if ShortcutAction::from_id(&id).is_some() {
                result.bindings.insert(id, keystroke);
            }
        }
        result
    }

    /// 保存当前快捷键绑定到数据库。
    pub(crate) fn save_shortcut_bindings(&self) {
        if let Err(err) = self.storage.save_shortcut_bindings(&self.shortcut_bindings) {
            tracing::warn!("shortcut bindings write skipped: {err}");
        }
    }

    /// 加载工作流快捷键绑定；存储为空或出错时回退空表。加载时做防御剪枝
    /// （撞静态键/同键重复/坏键位丢弃），有变化则把剪枝结果写回存储。
    pub(crate) fn load_workflow_shortcut_bindings(
        storage: &khaslana::AppStorage,
    ) -> khaslana::WorkflowShortcutBindings {
        let stored = storage
            .load_workflow_shortcut_bindings()
            .inspect_err(|err| tracing::warn!("workflow shortcut bindings load skipped: {err}"))
            .unwrap_or_default();
        let app_bindings = Self::load_shortcut_bindings(storage);
        let (pruned, changed) = prune_workflow_shortcut_bindings(&stored, &app_bindings);
        if changed {
            tracing::warn!("workflow shortcut bindings pruned on load");
            let _ = storage.save_workflow_shortcut_bindings(&pruned);
        }
        pruned
    }

    /// 保存工作流快捷键绑定到数据库（整体覆盖）。
    pub(crate) fn save_workflow_shortcut_bindings(&self) {
        if let Err(err) = self
            .storage
            .save_workflow_shortcut_bindings(&self.workflow_shortcut_bindings)
        {
            tracing::warn!("workflow shortcut bindings write skipped: {err}");
        }
    }

    /// 保存工作流绑定并全量重注册键位（写入后的统一出口，保证绑定即刻生效）。
    pub(crate) fn persist_workflow_shortcut_bindings(&mut self, cx: &mut Context<Self>) {
        self.save_workflow_shortcut_bindings();
        crate::register_all_key_bindings(
            &mut cx.deref_mut(),
            &self.shortcut_bindings,
            &self.workflow_shortcut_bindings,
            false,
        );
        cx.notify();
    }

    /// 加载布局偏好；存储为空或出错时回退全部默认值。
    fn load_layout_preferences(storage: &khaslana::AppStorage) -> khaslana::LayoutPreferences {
        storage
            .load_layout_preferences()
            .inspect_err(|err| tracing::warn!("layout preferences load skipped: {err}"))
            .unwrap_or_default()
    }

    /// 保存布局偏好（导航器展开 + 全部分割线位置 + 切换自动应用记住值）。
    ///
    /// 仅在离散用户动作后调用（拖拽结束/双击复位/导航器开合/详情卡折叠/
    /// 自动应用勾选），UI 线程同步写：单行 <200B 的本地 SQLite 写无感知
    /// 卡顿，同步保证操作顺序落库且「改完即关应用」不丢最后一次修改（与
    /// 主题/快捷键保存同模式）。
    pub(crate) fn save_layout_preferences(&self) {
        let preferences = khaslana::LayoutPreferences {
            navigator_visible: Some(self.context_navigator_preferences.visible),
            sidebar_width: Some(self.sidebar_width),
            changes_width: Some(self.changes_width),
            workflow_templates_width: Some(self.workflow_templates_width),
            history_files_width: Some(self.history_files_width),
            history_inspector_files_width: Some(self.history_inspector_files_width),
            history_graph_width: Some(self.history_graph_width),
            browse_tree_width: Some(self.browse_tree_width),
            wiki_left_width: Some(self.wiki_left_width),
            wiki_right_width: Some(self.wiki_right_width),
            history_details_height: self.history_details_height,
            history_inspector_height: Some(self.history_inspector_height),
            history_details_collapsed: self.history_details_collapsed,
            worktree_tree_view: self.worktree_tree_view,
        };
        if let Err(err) = self.storage.save_layout_preferences(&preferences) {
            tracing::warn!("layout preferences write skipped: {err}");
        }
    }

    fn save_diff_encoding_preferences(&self) {
        if let Err(err) = self
            .storage
            .save_diff_encoding_preferences(&self.diff_encoding_preferences)
        {
            tracing::warn!("diff encoding preferences write skipped: {err}");
        }
    }

    pub(crate) fn save_remote_credential_bindings(&self) {
        let Ok(bindings) = self.remote_credential_bindings.lock() else {
            tracing::warn!("remote credential bindings state read skipped");
            return;
        };
        if let Err(err) = self.storage.save_remote_credential_bindings(&bindings) {
            tracing::warn!("remote credential bindings write skipped: {err}");
        }
    }

    pub(crate) fn save_external_merge_settings(&self) {
        if let Err(err) = self
            .storage
            .save_external_merge_settings(&self.external_merge_settings)
        {
            tracing::warn!("external merge settings write skipped: {err}");
        }
    }

    fn apply_proxy_settings(&mut self, settings: NetworkProxySettings) -> bool {
        let changed = self.proxy_settings != settings;
        if changed && !self.can_change_device_proxy() {
            self.last_error = Some(khaslana::ui_i18n::encode(crate::remote_workspace_resources::BUSY, &[]));
            return false;
        }
        // 预检和写库之间不让出 UI。持久化失败不能断开仍使用旧配置的会话。
        if let Err(err) = self.storage.save_proxy_settings(&settings) {
            self.last_error = Some(repository_operations::repository_open_error(err));
            return false;
        }
        if changed {
            self.proxy_settings = settings;
            self.prepare_device_proxy_change();
        }
        true
    }

    pub(crate) fn diff_encoding_choice_for_path(&self, path: &Path) -> DiffEncodingChoice {
        self.diff_encoding_preferences
            .repositories
            .get(&normalize_repo_path(path))
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn current_diff_encoding_choice(&self) -> DiffEncodingChoice {
        if let Some(remote) = &self.remote_workspace {
            return self.remote_workspaces.encodings.get(&remote.location).copied().unwrap_or_default();
        }
        self.path_key()
            .and_then(|key| self.diff_encoding_preferences.repositories.get(&key).copied())
            .unwrap_or_default()
    }

    pub(crate) fn set_current_diff_encoding(&mut self, encoding: DiffEncodingChoice) {
        if let Some(remote) = &self.remote_workspace {
            let location = remote.location.clone();
            if let Err(err) = self.storage.save_remote_diff_encoding(&location, encoding) {
                self.last_error = Some(repository_operations::repository_open_error(err));
                return;
            }
            if encoding == DiffEncodingChoice::Auto {
                self.remote_workspaces.encodings.remove(&location);
            } else {
                self.remote_workspaces.encodings.insert(location, encoding);
            }
        } else if let Some(key) = self.path_key() {
            if encoding == DiffEncodingChoice::Auto {
                self.diff_encoding_preferences.repositories.remove(&key);
            } else {
                self.diff_encoding_preferences.repositories.insert(key, encoding);
            }
            self.save_diff_encoding_preferences();
        } else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        }
        self.status = khaslana::ui_i18n::encode(messages::DIFF_ENCODING_CHANGED_TO, &[("arg0", &(encoding.label()).to_string())]);
        self.reload_visible_diffs_after_encoding_change();
    }

    fn reload_visible_diffs_after_encoding_change(&mut self) {
        if self.is_remote_workspace() {
            self.reload_visible_diffs_after_options_change();
            return;
        }
        self.diff_cache.borrow_mut().clear();
        if let Some(diff) = self.diff.clone() {
            self.load_diff(diff.path.clone(), diff.scope.clone());
        }
        if self.main_mode == MainMode::History {
            if self.recovery.show_recovery {
                self.reload_recovery_diff();
            } else if let Some(path) = self.history_selected_file.clone() {
                self.select_history_file_with_reload(path, true);
            }
        }
        if self.main_mode == MainMode::Stash
            && let Some(path) = self.stash_preview.selected_file.clone()
        {
            self.select_stash_file(path, true);
        }
        if self.main_mode == MainMode::Browse {
            self.reload_browse_on_encoding_change();
        }
        if self.main_mode == MainMode::Blame {
            self.reload_blame_on_encoding_change();
        }
    }

    pub(crate) fn save_session(&self) {
        if self.restoring_session {
            return;
        }
        let mut seen = HashSet::new();
        let state = WorkspaceSession {
            tabs: self.tabs.iter().filter_map(RepoTabState::location)
                .filter(|location| seen.insert(repository_remote::location_key(location)))
                .collect(),
            active: self.active_tab().and_then(RepoTabState::location),
        };
        if let Err(err) = self.storage.save_workspace_session(&state) {
            tracing::warn!("session write skipped: {err}");
        }
    }

    pub(crate) fn restore_session(&mut self) {
        let Some(session) = self.load_session_state() else {
            return;
        };
        self.restoring_session = true;
        let mut restored = Vec::new();
        let mut failed = 0usize;
        let mut seen = BTreeSet::new();

        for location in session.tabs {
            if !seen.insert(repository_remote::location_key(&location)) {
                continue;
            }
            if let WorkspaceLocation::Local(path) = &location
                && (!path.exists() || GitService::open_worktree(path).is_err())
            {
                failed += 1;
                continue;
            }
            restored.push(location);
        }

        if restored.is_empty() {
            if failed > 0 {
                self.fallback_tab.last_error = Some(khaslana::ui_i18n::encode(messages::COULD_NOT_RESTORE_PREVIOUSLY_OPENED_REPOSITORIES, &[("failed", &(failed).to_string())]));
                self.fallback_tab.status = khaslana::ui_i18n::encode(messages::SESSION_RESTORE_FAILED, &[]);
            }
            self.restoring_session = false;
            self.save_session();
            return;
        }

        let active_key = session.active.as_ref().map(repository_remote::location_key);
        let mut active = None;
        for location in restored {
            let key = repository_remote::location_key(&location);
            let id = match location {
                WorkspaceLocation::Local(path) => self.ensure_tab_for_path(path),
                WorkspaceLocation::Remote(remote) => self.ensure_remote_tab(remote),
            };
            if active_key.as_deref() == Some(key.as_str()) {
                active = Some(id);
            }
        }
        if let Some(active) = active.or(self.active_tab) {
            self.active_tab = Some(active);
        }
        if failed > 0 {
            self.fallback_tab.last_error = Some(khaslana::ui_i18n::encode(messages::COULD_NOT_RESTORE_PREVIOUSLY_OPENED_REPOSITORIES, &[("failed", &(failed).to_string())]));
        }

        let tabs = self.tabs.iter().map(|tab| tab.id).collect::<Vec<_>>();
        for tab_id in tabs {
            if let Some(path) = self.tab(tab_id).and_then(|tab| tab.repo_path.clone()) {
                self.queue_repository_load(
                    tab_id,
                    path,
                    crate::operation_ui_resources::REFRESH_STARTED,
                    crate::operation_ui_resources::REFRESHED,
                    LoadPriority::Background,
                );
            }
        }
        self.restoring_session = false;
        self.save_session();
    }

    pub(crate) fn active_tab_state(&self) -> &RepoTabState {
        self.active_tab().unwrap_or_else(|| &self.fallback_tab)
    }

    pub(crate) fn active_tab_state_mut(&mut self) -> &mut RepoTabState {
        let id = self.active_tab;
        if let Some(id) = id
            && let Some(index) = self.tabs.iter().position(|tab| tab.id == id)
        {
            return &mut self.tabs[index];
        }
        &mut self.fallback_tab
    }

    pub(crate) fn service_for_tab(&self, tab_id: RepoTabId) -> GitService {
        self.service_with_proxy(tab_id, self.proxy_settings.clone())
    }

    fn service_with_proxy(&self, tab_id: RepoTabId, settings: NetworkProxySettings) -> GitService {
        GitService::new(
            Arc::new(TabCredentialProvider::new(
                self.credential_store.clone(),
                self.storage.clone(),
                self.remote_credential_bindings.clone(),
                self.tx.clone(),
                Some(tab_id),
                settings.clone(),
            )),
            Arc::new(TabProgress {
                tx: self.tx.clone(),
                tab_id,
            }),
        )
        .with_proxy_settings(settings)
        .with_host_trust_provider(Arc::new(repository_ssh_ui::TabHostTrustProvider {
            tx: self.tx.clone(), tab_id: Some(tab_id),
        }))
    }

    pub(crate) fn with_tab_context<R>(
        &mut self,
        tab_id: RepoTabId,
        f: impl FnOnce(&mut Self) -> R,
    ) -> Option<R> {
        self.tab(tab_id)?;
        let previous = self.active_tab;
        self.active_tab = Some(tab_id);
        let result = f(self);
        self.active_tab = previous
            .filter(|id| self.tab(*id).is_some())
            .or_else(|| self.tabs.first().map(|tab| tab.id));
        Some(result)
    }

    pub(crate) fn apply_status_event(
        &mut self,
        tab_id: Option<RepoTabId>,
        f: impl FnOnce(&mut Self),
    ) {
        if let Some(tab_id) = tab_id {
            let _ = self.with_tab_context(tab_id, f);
        } else {
            f(self);
        }
    }

    /// 全局测试类操作开始借用 busy：记录发起时的活动 tab 并置 busy。
    pub(crate) fn begin_global_test_busy(&mut self, status: &str) {
        self.global_busy_tab = self.active_tab;
        self.busy = true;
        self.status = status.into();
        self.last_error = None;
    }

    /// 复位全局测试借用的 tab busy；tab 已在测试期间关闭时静默忽略。
    pub(crate) fn end_global_test_busy(&mut self) {
        if let Some(tab_id) = self.global_busy_tab.take() {
            if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == tab_id) {
                tab.busy = false;
            }
        }
    }

    pub(crate) fn disabled_reason(
        &self,
        enabled: bool,
        fallback: &'static str,
    ) -> Option<&'static str> {
        if enabled {
            None
        } else if self.busy {
            Some(khaslana::ui_i18n::text(messages::AN_OPERATION_IS_RUNNING))
        } else if self.remote_workspace_offline() {
            Some(ui_text(remote_workspace_resources::OFFLINE))
        } else if !self.workspace_ready() {
            Some(khaslana::ui_i18n::text(messages::OPEN_A_REPOSITORY_FIRST_2))
        } else {
            Some(fallback)
        }
    }

    /// 入队凭据请求。返回 `true` 表示该请求被提升为当前待处理（此前没有
    /// pending），`false` 表示已排队（当前表单保持不动，用户输入不丢失）。
    pub(crate) fn enqueue_credential_request(&mut self, pending: PendingCredential) -> bool {
        if pending
            .tab_id
            .is_some_and(|tab_id| self.tab(tab_id).is_none())
        {
            return false;
        }
        if self.pending_credential.is_none() {
            self.pending_credential = Some(pending);
            true
        } else {
            self.pending_credentials.push_back(pending);
            false
        }
    }

    pub(crate) fn show_next_credential_request(&mut self) {
        self.pending_credential = None;
        while let Some(pending) = self.pending_credentials.pop_front() {
            if pending
                .tab_id
                .is_none_or(|tab_id| self.tab(tab_id).is_some())
            {
                self.pending_credential = Some(pending);
                self.prepare_current_credential_prompt();
                break;
            }
        }
    }

    pub(crate) fn prepare_current_credential_prompt(&mut self) {
        let Some(pending) = self.pending_credential.as_ref() else {
            return;
        };
        let request = pending.request.clone();
        self.save_credential = true;
        self.credential_scope = CredentialScope::RemoteUrl;
        self.credential_form_mode = credential_form_mode_for_request(&request);
        self.credential_use_ssh_agent = false;
        self.credential_username.set_value(
            request
                .username_from_url
                .clone()
                .unwrap_or_else(|| "git".to_string()),
        );
        self.credential_secret.clear();
        self.credential_key_path.clear();
        self.credential_passphrase.clear();
        self.credential_display_name.clear();
        self.credential_remote_url.set_value(request.url);
    }

    fn spawn_event_pump(rx: Receiver<UiEvent>, cx: &mut Context<Self>) {
        cx.spawn(async move |weak: WeakEntity<RepositoryView>, cx| {
            while let Ok(event) = rx.recv().await {
                if weak
                    .update(cx, |this, cx| {
                        this.handle_ui_event(event, cx);
                        this.drain_pending_events(cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
                let _ = cx.refresh();
            }
        })
        .detach();
    }

    pub(crate) fn drain_pending_events(&mut self, cx: &mut Context<Self>) {
        while let Ok(event) = self.rx.try_recv() {
            self.handle_ui_event(event, cx);
        }
        // 每批事件后同步任务栏进度：事件泵在最小化时仍运行（gpui 暂停渲染），
        // 不能只靠 render 路径；控制器内部去重，无变化不发 COM 调用。
        self.sync_taskbar_progress();
    }

    pub(crate) fn merge_metadata_snapshot(&mut self, snapshot: RepositorySnapshot) {
        let mut merged = self.snapshot.take().unwrap_or_default();
        let was_merge_in_progress = merged.merge_in_progress;
        let merge_in_progress = snapshot.merge_in_progress;
        let merge_message = snapshot.merge_message.clone();
        merged.path = snapshot.path;
        merged.head = snapshot.head;
        merged.branches = snapshot.branches;
        merged.remotes = snapshot.remotes;
        merged.tags = snapshot.tags;
        merged.stashes = snapshot.stashes;
        merged.conflicts = snapshot.conflicts;
        merged.merge_in_progress = merge_in_progress;
        merged.merge_message = snapshot.merge_message;
        merged.rebase_in_progress = snapshot.rebase_in_progress;
        self.repo_path = Some(merged.path.clone());
        self.sync_selected_remote(&merged);
        self.change_indexes = ChangeListIndexes::rebuild(&merged.changes);
        self.snapshot = Some(merged);
        self.sync_merge_message_transition(was_merge_in_progress, merge_in_progress, merge_message);
        self.sync_conflict_mode_with_snapshot();
    }

    pub(crate) fn replace_changes(&mut self, changes: Vec<khaslana::WorktreeChange>) {
        if let Some(snapshot) = self.snapshot.as_mut() {
            snapshot.changes = changes;
            self.change_indexes = ChangeListIndexes::rebuild(&snapshot.changes);
        } else {
            self.change_indexes = ChangeListIndexes::default();
        }
        self.prune_change_selection();
    }

    pub(crate) fn sync_conflict_mode_with_snapshot(&mut self) {
        if self.is_remote_workspace() { return; }
        let conflict_paths = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.conflicts.clone())
            .unwrap_or_default();
        let tab = self.active_tab_state_mut();
        sync_conflict_state_from_paths(
            &mut tab.main_mode,
            &mut tab.conflict_workbench,
            &conflict_paths,
        );

        if conflict_paths.is_empty() {
            return;
        }
        self.ensure_conflict_views_loaded();
        self.sync_conflict_editor_from_state();
        self.maybe_auto_open_external_merge_for_selected_conflict();
    }

    pub(crate) fn ensure_conflict_views_loaded(&mut self) {
        if self.conflict_workbench.loading { return }
        let paths: Vec<_> = self.snapshot.as_ref().map(|snapshot| snapshot.conflicts.iter()
            .filter(|path| !self.conflict_workbench.files.contains_key(*path) && !self.conflict_workbench.load_errors.contains_key(*path))
            .cloned().collect()).unwrap_or_default();
        if paths.is_empty() { return }
        let Some(tab_id) = self.active_tab_id() else { return };
        let Some(repo_path) = self.repo_path.clone() else { return };
        let service = self.service_for_tab(tab_id);
        self.conflict_workbench.load_generation = self.conflict_workbench.load_generation.wrapping_add(1);
        let generation = self.conflict_workbench.load_generation;
        let session_id = self.conflict_workbench.session_id;
        self.conflict_workbench.loading = true;
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            // 外层执行器会捕获 panic，但仍需要给本会话发收尾事件，不能留下 loading。
            let loaded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let repo = GitService::open_repository(&repo_path).map_err(|error| error.to_string());
                paths.iter().map(|path| {
                    let result = match &repo {
                        Ok(repo) => service.conflict_file_view(repo, Path::new(path)).map_err(|error| error.to_string()),
                        Err(error) => Err(error.clone()),
                    };
                    (path.clone(), result)
                }).collect::<Vec<_>>()
            }));
            let results = loaded.unwrap_or_else(|_| paths.into_iter().map(|path|
                (path, Err(khaslana::ui_i18n::text(messages::AN_ERROR_OCCURRED_WHILE_READING_CONFLICT_VERSIONS_SELECT_THE_FILE).into()))).collect());
            send_ui_event(&tx, UiEvent::ConflictFilesLoaded { tab_id, session_id, generation, results });
        });
    }

    pub(crate) fn sync_conflict_editor_from_state(&mut self) {
        let tab = self.active_tab_id();
        let path = self.conflict_workbench.selected_path.clone();
        if let Some(host) = self.conflict_editors.iter_mut().find(|host| Some(host.tab_id) == tab && Some(&host.path) == path.as_ref()) {
            host.jump_pending = true;
        }
    }

    pub(crate) fn select_conflict_file(&mut self, path: String) {
        self.conflict_workbench.load_errors.remove(&path);
        self.conflict_workbench.selected_path = Some(path.clone());
        self.conflict_workbench.selected_block = 0;
        self.conflict_workbench.show_base = false;
        self.conflict_workbench.clear_pending_resolve();
        self.ensure_conflict_views_loaded();
        if self.conflict_workbench.files.contains_key(&path) {
            self.sync_conflict_editor_from_state();
            self.maybe_auto_open_external_merge_for_selected_conflict();
            // 切换冲突文件后为新的选中文件补算三栏语法高亮
            let panes = [
                ConflictSyntaxPane::Ours,
                ConflictSyntaxPane::Theirs,
                ConflictSyntaxPane::Draft,
            ];
            self.schedule_conflict_syntax_for_selected(&panes);
        }
    }

    pub(crate) fn select_conflict_block(&mut self, index: usize) {
        let Some(path) = self.conflict_workbench.selected_path.clone() else {
            return;
        };
        let Some(view) = self.conflict_workbench.files.get(&path) else {
            return;
        };
        if view.blocks.is_empty() {
            self.conflict_workbench.selected_block = 0;
        } else {
            self.conflict_workbench.selected_block = index.min(view.blocks.len() - 1);
        }
        self.conflict_workbench.clear_pending_resolve();
        self.sync_conflict_editor_from_state();
    }

    pub(crate) fn step_conflict_block(&mut self, delta: isize) {
        let Some(path) = self.conflict_workbench.selected_path.clone() else {
            return;
        };
        let Some(view) = self.conflict_workbench.files.get(&path) else {
            return;
        };
        if view.blocks.is_empty() {
            return;
        }
        let current = self.conflict_workbench.selected_block as isize;
        let target = (current + delta).clamp(0, view.blocks.len() as isize - 1) as usize;
        self.select_conflict_block(target);
    }

    pub(crate) fn apply_selected_conflict_resolution(
        &mut self,
        resolution: ConflictBlockResolution,
    ) {
        let Some(path) = self.conflict_workbench.selected_path.clone() else {
            return;
        };
        let selected_block = self.conflict_workbench.selected_block;
        if let Some(view) = self.conflict_workbench.files.get_mut(&path) {
            view.apply_block_resolution(selected_block, resolution);
        }
        self.conflict_workbench.clear_pending_resolve();
        // 草稿文本已变，重算结果区语法高亮（seq 守卫丢弃乱序旧结果）
        self.schedule_conflict_syntax_for_selected(&[ConflictSyntaxPane::Draft]);
    }

    pub(crate) fn ignore_selected_conflict_block(&mut self) {
        let Some(path) = self.conflict_workbench.selected_path.clone() else {
            return;
        };
        let selected_block = self.conflict_workbench.selected_block;
        if let Some(view) = self.conflict_workbench.files.get_mut(&path) {
            view.ignore_block(selected_block);
        }
        self.conflict_workbench.clear_pending_resolve();
    }

    pub(crate) fn apply_selected_conflict_draft(&mut self, resolve: bool) {
        let Some(path) = self.conflict_workbench.selected_path.clone() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::SELECT_A_CONFLICTED_FILE_FIRST, &[]));
            return;
        };
        let Some(view) = self.conflict_workbench.files.get_mut(&path) else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::CONFLICT_FILE_DETAILS_HAVE_NOT_LOADED, &[]));
            return;
        };
        let unresolved_count = view.unresolved_block_count();
        let draft = view.draft.clone();
        if resolve && self
            .conflict_workbench
            .request_resolve_confirmation(path.clone(), unresolved_count)
        {
            self.active_dialog = Some(DialogState::ConfirmConflictResolve);
            return;
        }
        self.apply_conflict_draft_operation(path, draft, resolve);
    }

    pub(crate) fn confirm_pending_conflict_resolve(&mut self) {
        let Some(pending) = self.conflict_workbench.pending_resolve.clone() else {
            self.active_dialog = None;
            return;
        };
        let Some(draft) = self
            .conflict_workbench
            .files
            .get(&pending.path)
            .map(|view| view.draft.clone())
        else {
            self.conflict_workbench.clear_pending_resolve();
            self.active_dialog = None;
            self.last_error = Some(khaslana::ui_i18n::encode(messages::CONFLICT_FILE_DETAILS_HAVE_NOT_LOADED, &[]));
            return;
        };
        self.conflict_workbench.clear_pending_resolve();
        self.active_dialog = None;
        self.apply_conflict_draft_operation(pending.path, draft, true);
    }

    pub(crate) fn cancel_pending_conflict_resolve(&mut self) {
        self.conflict_workbench.clear_pending_resolve();
        self.active_dialog = None;
    }

    fn apply_conflict_draft_operation(&mut self, path: String, draft: String, resolve: bool) {
        if self.busy { return }
        let Some(tab_id) = self.active_tab_id() else { return };
        let Some(repo_path) = self.repo_path.clone() else { return };
        let session_id = self.conflict_workbench.session_id;
        let service = self.service_for_tab(tab_id);
        let label = if resolve {
            khaslana::ui_i18n::encode(messages::CONFLICT_RESULT_APPLIED_AND_MARKED_RESOLVED, &[])
        } else {
            khaslana::ui_i18n::encode(messages::CONFLICT_DRAFT_APPLIED_TO_THE_WORKING_TREE, &[])
        };
        self.spawn_operation_for_tab(Some(tab_id), label, move || {
            let mut repo = GitService::open_repository(repo_path)?;
            let snapshot = if resolve {
                service.apply_conflict_draft_and_resolve(&mut repo, Path::new(&path), &draft)?
            } else {
                service.apply_conflict_draft(&mut repo, Path::new(&path), &draft)?
            };
            Ok(UiEvent::ConflictDraftApplied { tab_id, session_id, path, draft, snapshot, resolve })
        });
    }

    pub(crate) fn prune_change_selection(&mut self) {
        let Some(snapshot) = self.snapshot.as_ref() else {
            self.change_selection.clear();
            return;
        };
        let staged = snapshot
            .changes
            .iter()
            .filter(|change| change.staged.is_some())
            .map(|change| change.path.clone())
            .collect::<BTreeSet<_>>();
        let unstaged = snapshot
            .changes
            .iter()
            .filter(|change| change.unstaged.is_some())
            .map(|change| change.path.clone())
            .collect::<BTreeSet<_>>();
        self.change_selection
            .staged
            .retain(|path| staged.contains(path));
        self.change_selection
            .unstaged
            .retain(|path| unstaged.contains(path));
        if self
            .change_selection
            .staged_anchor
            .as_ref()
            .is_some_and(|path| !staged.contains(path))
        {
            self.change_selection.staged_anchor = None;
        }
        if self
            .change_selection
            .unstaged_anchor
            .as_ref()
            .is_some_and(|path| !unstaged.contains(path))
        {
            self.change_selection.unstaged_anchor = None;
        }
    }

    /// 恢复输入只归属当前恢复页或恢复分支弹窗，隐藏宿主的迟到事件不得触发查询或提交。
    pub(crate) fn recovery_field_accepts_input(&self, field: FieldId) -> bool {
        match field {
            FieldId::ReflogSearch => {
                self.main_mode == MainMode::History
                    && self.recovery.show_recovery
                    && self.active_dialog.is_none()
                    && self.settings_center.is_none()
            }
            FieldId::RecoveryBranchName => {
                self.active_dialog == Some(DialogState::CreateRecoveryBranch)
                    && !self.recovery.has_operation()
            }
            _ => true,
        }
    }

    pub(crate) fn submit_focused_field(&mut self, field: FieldId, cx: &mut Context<Self>) {
        if !self.recovery_field_accepts_input(field) {
            return;
        }
        if field.is_device_field() {
            if self.active_dialog == Some(DialogState::RemoteDevice) {
                self.submit_device_dialog();
            }
            return;
        }
        if self.is_remote_workspace() && matches!(field,
            FieldId::ReflogSearch | FieldId::BrowseCodeSearch | FieldId::RecoveryBranchName
            | FieldId::BranchName | FieldId::BranchRename | FieldId::StashMessage
            | FieldId::TagName | FieldId::RemoteName | FieldId::RemoteUrl) {
            self.remote_unsupported();
            return;
        }
        if field == FieldId::ReflogSearch {
            self.refresh_recovery_query(cx, false);
        } else if field == FieldId::BrowseCodeSearch {
            self.navigate_browse_code_search(true);
        } else if field == FieldId::WikiSearch {
            if self.main_mode == MainMode::Wiki && self.active_dialog.is_none() {
                self.wiki_confirm_omni_selection();
            }
        } else if field == FieldId::WikiFind {
            if self.main_mode == MainMode::Wiki && self.active_dialog.is_none() {
                self.navigate_wiki_find(true);
            }
        } else if field == FieldId::RecoveryBranchName {
            self.submit_recovery_branch(cx);
        } else if matches!(field, FieldId::CommitMessage) {
            self.commit();
        } else if matches!(field, FieldId::CloneUrl | FieldId::ClonePath) {
            if self.active_dialog == Some(DialogState::CloneRepo) {
                self.clone_repo();
            }
        } else if matches!(field, FieldId::BranchName) {
            if self.active_dialog == Some(DialogState::CreateBranch) {
                self.create_branch();
            }
        } else if matches!(field, FieldId::BranchRename) {
            if let Some(DialogState::RenameBranch { branch }) = self.active_dialog.clone() {
                self.rename_branch(branch);
            }
        } else if matches!(field, FieldId::StashMessage) {
            if self.active_dialog == Some(DialogState::StashForm) {
                self.save_stash();
            }
        } else if matches!(field, FieldId::TagName) {
            if matches!(self.active_dialog, Some(DialogState::TagForm { .. })) {
                self.create_tag();
            }
        } else if matches!(field, FieldId::RemoteName | FieldId::RemoteUrl) {
            if let Some(DialogState::RemoteForm { editing }) = self.active_dialog.clone() {
                self.save_remote(editing);
            }
        } else if matches!(field, FieldId::RemoteBranchName) {
            if let Some(DialogState::RemoteBranchOperation { kind }) = self.active_dialog.clone() {
                self.confirm_remote_branch_operation(kind);
            }
        } else if matches!(field, FieldId::RemoteBranchSearch) {
            self.remote_branch_operation.branch_dropdown_open = false;
        } else if matches!(
            field,
            FieldId::ProxyHttpUrl | FieldId::ProxyHttpsUrl | FieldId::ProxySocks5Url | FieldId::ProxyExclusions
        ) {
            if self.settings_center == Some(SettingsCategory::Proxy) && !self.busy {
                self.save_network_proxy_settings();
                self.notify_settings_save(khaslana::ui_i18n::encode(messages::PROXY_SETTINGS_SAVED, &[]), cx);
            }
        } else if matches!(
            field,
            FieldId::GitConfigUserName | FieldId::GitConfigUserEmail | FieldId::GitConfigDefaultBranch
        ) {
            if self.settings_center == Some(SettingsCategory::GitConfig) {
                self.save_git_config();
            }
        } else if matches!(field, FieldId::ExternalMergeIntellijPath) {
            if self.settings_center == Some(SettingsCategory::ExternalMerge) {
                self.save_external_merge_settings_from_form_and_resume();
            }
        } else if matches!(
            field,
            FieldId::AiBaseUrl | FieldId::AiApiKey | FieldId::AiModel
                | FieldId::AiTemperature | FieldId::AiMaxTokens
                | FieldId::AiRequestTimeout | FieldId::AiReasoningEffort
        ) {
            if self.settings_center == Some(SettingsCategory::Ai) {
                self.save_ai_provider_settings_from_form();
            }
        } else if matches!(field, FieldId::AiMcpServerId | FieldId::AiMcpCommand | FieldId::AiMcpArgs) {
            if self.active_dialog == Some(DialogState::AiMcpForm) {
                self.save_ai_mcp_form();
            }
        } else if matches!(field, FieldId::SshKeyName | FieldId::SshKeyComment | FieldId::SshKeyPassphrase | FieldId::SshKeyPassphraseConfirm) {
            if self.active_dialog == Some(DialogState::GenerateSshKey) {
                self.generate_managed_ssh_key();
            }
        } else if matches!(field, FieldId::CredentialTestUrl) {
            if matches!(self.active_dialog, Some(DialogState::TestCredential { .. })) {
                self.confirm_test_credential();
            }
        } else if matches!(
            field,
            FieldId::CredentialSecret
                | FieldId::CredentialPassphrase
                | FieldId::CredentialUsername
                | FieldId::CredentialKeyPath
                | FieldId::CredentialRemoteUrl
                | FieldId::CredentialDisplayName
        ) {
            if matches!(self.active_dialog, Some(DialogState::CredentialForm { .. })) {
                self.save_credential_form();
            } else {
                self.use_credentials();
            }
        }
    }

    pub(crate) fn notify_text_field_changed(&mut self, field: FieldId) {
        if field == FieldId::CredentialKeyPath {
            self.ssh_ui.generated_passphrase = None;
            self.ssh_ui.generation = self.ssh_ui.generation.wrapping_add(1);
        }
        if field == FieldId::ReflogSearch {
            self.recovery_search_changed();
        } else if field == FieldId::RecoveryBranchName {
            self.recovery_branch_name_changed();
        }
        if field == FieldId::CodePaletteSearch {
            self.sync_code_search_scope();
        }
        if field == FieldId::BrowseCodeSearch {
            self.refresh_browse_code_search(true);
        }
        if field == FieldId::BrowseFileSearch {
            self.on_browse_file_search_changed();
        }
        if field == FieldId::WikiProjectFilter {
            self.on_wiki_project_filter_changed();
        }
        if field == FieldId::WikiSearch {
            self.on_wiki_search_changed();
        }
        if field == FieldId::WikiFind {
            self.refresh_wiki_find(true);
        }
        if matches!(field, FieldId::WorkflowInput(_)) {
            self.workflow_input_changed();
        }
        // 编辑器文本框值变化即同步回纯数据层（预览/保存校验都读数据层）
        if let FieldId::WorkflowEditor(editor_id) = field {
            self.workflow_editor_field_changed(editor_id);
        }
    }

    pub(crate) fn focused_text_field(&self, window: &Window, cx: &App) -> Option<FieldId> {
        let field = self.focused_field(window, cx)?;
        if self.active_operation_blocker_message().is_some()
            && !self.operation_blocker_allows_text_field(field)
        {
            return None;
        }
        Some(field)
    }

    pub(crate) fn operation_blocker_allows_text_field(&self, field: FieldId) -> bool {
        self.pending_credential.is_some()
            && matches!(
                field,
                FieldId::CredentialUsername
                    | FieldId::CredentialSecret
                    | FieldId::CredentialKeyPath
                    | FieldId::CredentialPassphrase
            )
    }

    pub(crate) fn text_submit(
        &mut self,
        _: &TextSubmit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 顶层模态归属校验：焦点不在最上层模态浮层内时忽略提交——遮罩下
        // 的输入框（被 AI 思考窗盖住的工作流编辑器、被确认框盖住的提交框）
        // 不应响应 Enter / Ctrl+Enter 触发用户看不见的操作。
        if let Some(handle) = self.top_modal_focus_handle() {
            if !handle.contains_focused(window, cx) {
                return;
            }
        }
        if let Some(field) = self
            .focused_kit_field(window, cx)
            .or_else(|| self.focused_text_field(window, cx))
        {
            if (field.is_device_field() || matches!(field, FieldId::ProxyExclusions | FieldId::SshKeyName | FieldId::SshKeyComment | FieldId::SshKeyPassphrase | FieldId::SshKeyPassphraseConfirm))
                && self.kit_field_has_ime_composition(field, window, cx) {
                return;
            }
            if !self.submit_workflow_document_field(field, cx) {
                self.submit_focused_field(field, cx);
            }
            cx.notify();
        }
    }

    fn focused_field(&self, window: &Window, cx: &App) -> Option<FieldId> {
        // 已迁移到 Kit 的字段由 Kit 输入独占键盘（含 IME）。若这里仍把它们
        // 报给自绘 action 处理，同一个按键会被写两遍：Kit 改 InputState、
        // 自绘 action 改表单真值，下一帧同步再把真值推回 Kit，输入直接坏掉。
        if self.kit_field_focused(window, cx) {
            return None;
        }
        DEDICATED_FIELDS
            .iter()
            .find_map(|(id, access)| access(self).focus.is_focused(window).then_some(*id))
            .or_else(|| self.focused_workflow_input(window))
            .or_else(|| self.workflow_editor_focused_field(window))
    }

    pub(crate) fn field(&self, id: FieldId) -> &TextFieldState {
        match id {
            FieldId::WorkflowInput(index) => self.workflow_input_field(index),
            // 编辑器字段经独立寻址（渲染前 ensure 已初始化；弹窗关闭瞬间
            // 的在途渲染回落到静态字段兜底）。
            FieldId::WorkflowEditor(editor_id) => self
                .workflow_editor_field_ref(editor_id)
                .unwrap_or(&self.branch_name),
            // 经 DEDICATED_FIELDS 单一注册表查找：与 focused_field 共用一份
            // 清单，漏注册会在此处 panic（首次渲染即暴露）而非静默丢输入。
            _ => DEDICATED_FIELDS
                .iter()
                .find_map(|(field_id, access)| (*field_id == id).then(|| access(self)))
                .expect("FieldId 未注册到 DEDICATED_FIELDS"),
        }
    }

    /// 字段的严格只读寻址：目标不存在时返回 `None`，不做任何兜底。
    ///
    /// 与 [`Self::field`] 的区别在于动态字段：`field()` 对越界/未初始化的
    /// 工作流字段回落到 `branch_name` 满足借用契约（渲染路径不能 panic），
    /// 而 Kit 宿主的事件回调必须区分「字段还在」与「字段已消失」——后者要
    /// 静默丢弃事件，落兜底会把孤儿输入写进无关表单。静态字段永远存在，
    /// 两个方法行为一致。
    pub(crate) fn try_field(&self, id: FieldId) -> Option<&TextFieldState> {
        match id {
            FieldId::WorkflowInput(index) => self
                .workflow_state
                .inputs
                .get(index)
                .map(|input| &input.field),
            FieldId::WorkflowEditor(editor_id) => self.workflow_editor_field_ref(editor_id),
            _ => DEDICATED_FIELDS
                .iter()
                .find_map(|(field_id, access)| (*field_id == id).then(|| access(self))),
        }
    }

    /// 字段的严格可变寻址：目标不存在时返回 `None`，不做任何兜底。
    /// 语义与 [`Self::try_field`] 对称，供 Kit 宿主的 Change 回调写回真值。
    pub(crate) fn try_field_mut(&mut self, id: FieldId) -> Option<&mut TextFieldState> {
        match id {
            FieldId::WorkflowInput(index) => match self.workflow_state.inputs.get_mut(index) {
                Some(_) => Some(&mut self.workflow_state.inputs[index].field),
                None => None,
            },
            FieldId::WorkflowEditor(editor_id) => self.workflow_editor_field_ref_mut(editor_id),
            // 静态字段经 field_mut 的穷举 match（未注册的变体会在编译期
            // 暴露）；返回 Option 只是为了与动态字段的签名统一。
            _ => Some(self.field_mut(id)),
        }
    }

    pub(crate) fn field_mut(&mut self, id: FieldId) -> &mut TextFieldState {
        match id {
            FieldId::CloneUrl => &mut self.clone_url,
            FieldId::ClonePath => &mut self.clone_path,
            FieldId::BranchName => &mut self.branch_name,
            FieldId::BranchRename => &mut self.branch_rename,
            FieldId::RemoteName => &mut self.remote_name,
            FieldId::RemoteUrl => &mut self.remote_url,
            FieldId::CommitMessage => &mut self.commit_message,
            FieldId::StashMessage => &mut self.stash_message,
            FieldId::TagName => &mut self.tag_name,
            FieldId::TagMessage => &mut self.tag_message,
            FieldId::CredentialUsername => &mut self.credential_username,
            FieldId::CredentialSecret => &mut self.credential_secret,
            FieldId::CredentialKeyPath => &mut self.credential_key_path,
            FieldId::CredentialPassphrase => &mut self.credential_passphrase,
            FieldId::DeviceName => &mut self.device_dialog.name,
            FieldId::DeviceHost => &mut self.device_dialog.host,
            FieldId::DevicePort => &mut self.device_dialog.port,
            FieldId::DeviceUsername => &mut self.device_dialog.username,
            FieldId::DeviceSecret => &mut self.device_dialog.secret,
            FieldId::DeviceKeyPath => &mut self.device_dialog.key_path,
            FieldId::DeviceRoot => &mut self.device_dialog.root,
            FieldId::SshKeyName => &mut self.ssh_ui.name,
            FieldId::SshKeyComment => &mut self.ssh_ui.comment,
            FieldId::SshKeyPassphrase => &mut self.ssh_ui.passphrase,
            FieldId::SshKeyPassphraseConfirm => &mut self.ssh_ui.passphrase_confirm,
            FieldId::CredentialRemoteUrl => &mut self.credential_remote_url,
            FieldId::CredentialTestUrl => &mut self.credential_test_url,
            FieldId::CredentialDisplayName => &mut self.credential_display_name,
            FieldId::ConflictEditor => &mut self.conflict_editor,
            FieldId::RemoteBranchName => &mut self.remote_branch_name,
            FieldId::RemoteBranchSearch => &mut self.remote_branch_search,
            FieldId::RepoSwitcherSearch => &mut self.repo_switcher_search,
            FieldId::CodeIndexFilter => &mut self.code_index_filter,
            FieldId::AiSettingsCategorySearch => &mut self.ai_settings_category_search,
            FieldId::CodePaletteSearch => &mut self.code_palette_search,
            FieldId::BrowseFileSearch => &mut self.browse_file_search,
            FieldId::BrowseCodeSearch => &mut self.browse_code_search,
            FieldId::WikiSearch => &mut self.wiki_search,
            FieldId::WikiProjectFilter => &mut self.wiki_project_filter,
            FieldId::WikiFind => &mut self.wiki_find,
            FieldId::CommitGraphSearch => &mut self.commit_graph_search,
            FieldId::CommitGraphBranchSearch => &mut self.commit_graph_branch_search,
            FieldId::WorktreeChangeFilter => &mut self.worktree_change_filter,
            FieldId::ReflogSearch => &mut self.recovery.search,
            FieldId::RecoveryBranchName => &mut self.recovery.branch_name,
            FieldId::SidebarLocalBranchSearch => &mut self.sidebar_local_branch_search,
            FieldId::SidebarRemoteBranchSearch => &mut self.sidebar_remote_branch_search,
            FieldId::ProxyHttpUrl => &mut self.proxy_http_url,
            FieldId::ProxyHttpsUrl => &mut self.proxy_https_url,
            FieldId::ProxySocks5Url => &mut self.proxy_socks5_url,
            FieldId::ProxyExclusions => &mut self.proxy_exclusions,
            FieldId::GitConfigUserName => &mut self.git_config_ui.user_name,
            FieldId::GitConfigUserEmail => &mut self.git_config_ui.user_email,
            FieldId::GitConfigDefaultBranch => &mut self.git_config_ui.default_branch,
            FieldId::AiBaseUrl => &mut self.ai_base_url,
            FieldId::AiApiKey => &mut self.ai_api_key,
            FieldId::AiModel => &mut self.ai_model,
            FieldId::AiTemperature => &mut self.ai_temperature,
            FieldId::AiMaxTokens => &mut self.ai_max_tokens,
            FieldId::AiRequestTimeout => &mut self.ai_request_timeout,
            FieldId::AiReasoningEffort => &mut self.ai_reasoning_effort,
            FieldId::AiMcpServerId => &mut self.ai_extensions.mcp_id,
            FieldId::AiMcpCommand => &mut self.ai_extensions.mcp_command,
            FieldId::AiMcpArgs => &mut self.ai_extensions.mcp_args,
            FieldId::ExternalMergeIntellijPath => &mut self.external_merge_intellij_path,
            FieldId::WorkflowInput(index) => self.workflow_input_field_mut(index),
            // 编辑器字段惰性初始化需要 Context（focus_handle）；
            // 编辑器未打开而字段仍被寻址（弹窗关闭瞬间的在途事件）时
            // 退回一个无关紧要的静态字段，保证返回值满足借用契约。
            FieldId::WorkflowEditor(editor_id) => {
                return workflow_editor_field_or_fallback(self, editor_id);
            }
        }
    }

    pub(crate) fn browse_open(&mut self) {
        self.status = khaslana::ui_i18n::encode(messages::SELECTING_A_REPOSITORY_FOLDER, &[]);
        self.last_error = None;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let path = rfd::FileDialog::new().pick_folder();
            send_ui_event(&tx, UiEvent::OpenRepositoryFolderSelected { path });
        });
    }

    pub(crate) fn browse_clone_target(&mut self) {
        self.status = khaslana::ui_i18n::encode(messages::SELECTING_A_PARENT_FOLDER_FOR_CLONING, &[]);
        self.last_error = None;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let path = rfd::FileDialog::new().pick_folder();
            send_ui_event(&tx, UiEvent::CloneTargetFolderSelected { path });
        });
    }

    pub(crate) fn open_clone_dialog(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.close_popups();
        // 保留上次填写的 URL/父目录：失败关闭后重开可直接修改重试，
        // 不必重新输入；子模块开关仍回到默认值。
        self.clone_recursive_submodules = default_clone_recursive_submodules();
        self.active_dialog = Some(DialogState::CloneRepo);
        self.last_error = None;
        // 初始输入焦点由浮层挂载后的统一回调设置。
    }

    pub(crate) fn open_create_branch_dialog(&mut self) {
        if self.repo_path.is_none() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        }
        self.close_popups();
        self.branch_name.clear();
        self.create_branch_checkout = true;
        // 基础分支默认当前 HEAD 所在分支（与触发器显示一致，菜单勾选落点相同）；
        // 分离 HEAD 时留空，创建时以 HEAD 提交为起点。
        self.create_branch_base = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| remote_branch_operation::current_local_branch(snapshot))
            .map(|branch| branch.name.clone());
        self.active_dialog = Some(DialogState::CreateBranch);
        self.last_error = None;
    }

    pub(crate) fn open_rename_branch_dialog(&mut self, branch: String) {
        self.close_popups();
        self.branch_rename.set_value(branch.clone());
        self.active_dialog = Some(DialogState::RenameBranch { branch });
        self.last_error = None;
    }

    pub(crate) fn close_popups(&mut self) {
        self.cancel_wiki_entry();
        if self.active_dialog == Some(DialogState::RemoteDevice) {
            self.cancel_device_dialog_task();
            self.device_dialog.clear();
        }
        // 全局搜索面板与其他弹层互斥：任何新弹层打开前都要关掉它。
        self.code_search_palette = None;
        if self.active_dialog == Some(DialogState::CreateRecoveryBranch) {
            self.close_recovery_dialog();
        }
        self.active_dialog = None;
        self.ai_review_history = None;
        self.close_popup_menus();
    }

    // 弹窗内部操作（如拖动目录滚动条）只能收起菜单，不能关闭承载它的弹窗。
    pub(crate) fn close_popup_menus(&mut self) {
        self.remote_branch_operation.branch_dropdown_open = false;
        self.remote_branch_search.clear();
        self.branch_context_menu = None;
        self.remote_context_menu = None;
        self.change_context_menu = None;
        self.file_path_context_menu = None;
        self.credential_context_menu = None;
        self.tag_context_menu = None;
        self.stash_context_menu = None;
        self.commit_context_menu = None;
        self.workflow_template_context_menu = None;
        self.encoding_menu_target = None;
        self.encoding_menu_closed_by_capture = None;
        self.commit_graph_branch_menu_closed_by_capture = false;
        self.active_tab_state_mut().commit_graph.branch_menu_open = false;
        self.commit_graph_branch_search.clear();
        self.context_navigator_overlay_open = false;
        self.active_tab_state_mut().wiki.omni_open = false;
        self.close_repo_switcher();
        // 工作流编辑器的下拉（类型/守卫）在弹窗关闭时一并收起，防陈旧态。
        self.workflow_editor_close_menus();
    }

    /// Esc 只关闭最上层且可取消的浮层；返回 true 表示本次按键已消费。
    pub(crate) fn dismiss_topmost_cancellable_overlay(&mut self) -> bool {
        // 关闭顺序自顶到底，与 `render` 尾部的挂载顺序（后者画在上层）一致。
        // 「需要凭据」面板挂最顶：Esc 等价于它的「取消」按钮，中止当前 git 操作。
        if self.pending_credential.is_some() {
            self.cancel_credential_request();
            return true;
        }
        if self.remote_branch_operation.branch_dropdown_open {
            self.remote_branch_operation.branch_dropdown_open = false;
            self.remote_branch_search.clear();
            return true;
        }
        if self.commit_graph.branch_menu_open {
            self.commit_graph.branch_menu_open = false;
            self.commit_graph_branch_search.clear();
            return true;
        }
        if self.workflow_editor_menu_open() {
            self.workflow_editor_close_menus();
            return true;
        }
        if self.repo_switcher_menu.is_some() {
            self.close_repo_switcher();
            return true;
        }
        if self.main_mode == MainMode::Wiki && self.wiki.omni_open {
            self.wiki.omni_open = false;
            return true;
        }
        if self.branch_context_menu.is_some()
            || self.remote_context_menu.is_some()
            || self.change_context_menu.is_some()
            || self.file_path_context_menu.is_some()
            || self.credential_context_menu.is_some()
            || self.tag_context_menu.is_some()
            || self.stash_context_menu.is_some()
            || self.commit_context_menu.is_some()
            || self.workflow_template_context_menu.is_some()
            || self.encoding_menu_target.is_some()
            || self.context_navigator_overlay_open
        {
            self.branch_context_menu = None;
            self.remote_context_menu = None;
            self.change_context_menu = None;
            self.file_path_context_menu = None;
            self.credential_context_menu = None;
            self.tag_context_menu = None;
            self.stash_context_menu = None;
            self.commit_context_menu = None;
            self.workflow_template_context_menu = None;
            self.encoding_menu_target = None;
            self.context_navigator_overlay_open = false;
            return true;
        }
        // AI 思考窗不可取消（任务在后台继续），Esc 复用「后台运行」语义：
        // 只收起弹窗，绝不穿透关闭被它遮住的父层（如工作流编辑器）。
        if self.ai_thinking_overlay.is_some() {
            self.close_ai_thinking_overlay();
            return true;
        }
        if self.code_search_palette.is_some() {
            self.close_code_search();
            return true;
        }
        if self.ai_review_history.is_some() {
            self.ai_review_history = None;
            return true;
        }
        if matches!(self.active_dialog, Some(DialogState::VerifySshHost { .. })) {
            self.close_dialog();
            return true;
        }
        #[cfg(windows)]
        if matches!(self.active_dialog, Some(DialogState::ConfirmInitDirectory { .. })) {
            self.close_dialog();
            return true;
        }
        if self.active_dialog.is_some() && !self.busy {
            self.close_dialog();
            return true;
        }
        if self.settings_center.is_some() && !self.busy {
            self.close_settings_center();
            return true;
        }
        if self.workflow_document_editor_visible() && !self.busy {
            self.close_workflow_editor();
            return true;
        }
        if self.main_mode == MainMode::Browse && self.browse.code_search.open {
            self.close_browse_code_search();
            return true;
        }
        false
    }

    // ── 顶层浮层焦点圈与焦点恢复（R1 / R7） ──────────────────────────

    /// 当前最上层浮层，以实际挂载顺序为准。
    pub(crate) fn top_overlay_kind(&self) -> TopOverlayKind {
        self.overlay_focus_layers().last().map(|layer| layer.0).unwrap_or_else(|| {
            if self.any_popup_menu_open() { TopOverlayKind::PopupMenu } else { TopOverlayKind::None }
        })
    }

    /// 模态和受键盘模型管理的菜单都有焦点圈；其余下拉保留自身输入焦点。
    fn modal_focus_handle(&self, kind: TopOverlayKind) -> Option<FocusHandle> {
        match kind {
            TopOverlayKind::CredentialPrompt => Some(self.credential_prompt_focus.clone()),
            TopOverlayKind::AiThinking => Some(self.ai_thinking_focus.clone()),
            TopOverlayKind::CodePalette => Some(self.code_palette_focus.clone()),
            TopOverlayKind::ReviewHistory => Some(self.review_history_focus.clone()),
            TopOverlayKind::Dialog => self.workflow_document_picker_focus()
                .filter(|_| self.active_dialog.is_none()).or_else(|| Some(self.dialog_focus.clone())),
            TopOverlayKind::Settings => Some(self.settings_center_focus.clone()),
            // 只有受键盘模型支持的右键菜单才把焦点收进容器：仓库切换下拉、
            // 编码菜单等没有挂焦点圈的容器，抢焦点会把它们的输入框焦点
            // 落到没有元素跟踪的死句柄上。
            TopOverlayKind::PopupMenu => self
                .tracked_context_menu_open()
                .then(|| self.context_menu_focus.clone()),
            TopOverlayKind::None => None,
        }
    }

    /// 当前最上层模态浮层的焦点圈句柄（无模态时为 None）。
    pub(crate) fn top_modal_focus_handle(&self) -> Option<FocusHandle> {
        let kind = self.top_overlay_kind();
        if kind.is_modal() || self.tracked_context_menu_open() {
            self.modal_focus_handle(kind)
        } else {
            None
        }
    }

    /// 标记浮层已关闭：下一帧渲染时把焦点还给进入浮层前的触发器
    /// （目标已销毁则回退父层焦点圈，最后回退应用根）。鼠标关闭与键盘
    /// 关闭共用这一路径；由 `maintain_overlay_focus` 在 render 顶部执行。
    pub(crate) fn request_overlay_focus_restore(&mut self) {
        self.overlay_focus_return.restore_pending = true;
    }

    /// 按实际挂载顺序列出需要管理焦点的浮层。无遮罩菜单是否接管焦点
    /// 由其键盘模型决定，与 is_modal 分开；父层即使被覆盖也保留返回记录。
    fn overlay_focus_layers(&self) -> Vec<OverlayFocusKey> {
        let mut layers = Vec::new();
        // V2 主页面没有焦点圈；步骤选择器位于设置、真正的对话框等浮层之下。
        if self.workflow_document_picker_focus().is_some() {
            layers.push((TopOverlayKind::Dialog, None));
        }
        let mut push = |kind, visible| {
            if visible {
                layers.push((kind, None));
            }
        };
        push(TopOverlayKind::ReviewHistory, self.ai_review_history.is_some());
        push(TopOverlayKind::PopupMenu,
            self.tracked_context_menu_open() && self.credential_context_menu.is_none());
        push(TopOverlayKind::Settings, self.settings_center.is_some());
        if let Some(dialog) = self.dialog_before_window_close.as_ref() {
            layers.push((TopOverlayKind::Dialog, Some(dialog.clone())));
        }
        if let Some(dialog) = self.active_dialog.as_ref() {
            layers.push((TopOverlayKind::Dialog, Some(dialog.clone())));
        }
        for (kind, visible) in [
            (TopOverlayKind::CodePalette, self.code_search_palette.is_some()),
            (TopOverlayKind::AiThinking, self.ai_thinking_overlay.is_some()),
            (TopOverlayKind::PopupMenu, self.credential_context_menu.is_some()),
            (TopOverlayKind::CredentialPrompt, self.pending_credential.is_some()),
        ] {
            if visible {
                layers.push((kind, None));
            }
        }
        layers
    }

    /// 背景分隔条不能绕过任何模态层；不能只检查普通 active_dialog。
    pub(crate) fn background_pointer_blocked(&self) -> bool {
        self.overlay_focus_layers().iter().any(|layer| layer.0.is_modal())
    }

    pub(crate) fn pointer_overlay_key(&self) -> Option<OverlayFocusKey> {
        self.overlay_focus_layers().last().cloned()
    }

    /// 渲染前只记录进入/退出关系；新树完成后再验证目标是否仍挂载。
    /// 同帧替换继承原触发器，关闭父子多层时恢复最外层的返回目标。
    pub(crate) fn maintain_overlay_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu_keyboard.borrow_mut().actions.clear();
        let restore_pending = std::mem::take(&mut self.overlay_focus_return.restore_pending);
        let layers = self.overlay_focus_layers();
        // 遮罩可能吞掉 mouse-up；进入模态时主动结束旧拖拽，不能等鼠标再次移动。
        if self.background_pointer_blocked() {
            for target in [ResizeTarget::Sidebar, ResizeTarget::Changes,
                ResizeTarget::WorkflowTemplates, ResizeTarget::HistoryFiles,
                ResizeTarget::HistoryInspectorFiles, ResizeTarget::HistoryDetails,
                ResizeTarget::HistoryInspectorHeight, ResizeTarget::BrowseFiles,
                ResizeTarget::HistoryGraph, ResizeTarget::WikiLeft,
                ResizeTarget::WikiRight] {
                if self.resize_state(target).is_some() {
                    self.finish_resize_column(target);
                }
            }
        }
        if self.scrollbar_drag.as_ref().is_some_and(|drag|
            crate::ui_helpers::pointer_drag_should_end(&drag.overlay_key, &self.pointer_overlay_key(), true)) {
            self.scrollbar_drag = None;
        }
        let current = window.focused(cx).map(|handle| handle.downgrade());
        let change = self.overlay_focus_return.stack.reconcile(&layers, current.clone())
            .or_else(|| restore_pending.then_some(OverlayFocusChange {
                entering: false,
                return_to: current,
            }));
        let Some(change) = change else {
            return;
        };
        self.overlay_focus_return.generation = self.overlay_focus_return.generation.wrapping_add(1);
        let generation = self.overlay_focus_return.generation;
        let view = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = view.update(cx, |this, cx| {
                // 快速开关/替换后，旧帧的回调不得抢走新浮层焦点。
                if this.overlay_focus_return.generation != generation
                    || this.overlay_focus_layers() != layers
                {
                    return;
                }
                let kind = layers.last().map(|layer| layer.0).unwrap_or_default();
                let container = this.modal_focus_handle(kind);
                let allowed = |handle: &FocusHandle| {
                    this.shell_focus.contains(handle, window)
                        && container.as_ref().is_none_or(|parent| parent.contains(handle, window))
                };
                if !change.entering {
                    if let Some(handle) = change.return_to.and_then(|weak| weak.upgrade()) {
                        if allowed(&handle) {
                            window.focus(&handle, cx);
                            return;
                        }
                    }
                } else if window.focused(cx).as_ref().is_some_and(&allowed) {
                    // 开窗入口显式设置的初始控件焦点已经有效时保留它。
                    return;
                }
                let preferred = match kind {
                    TopOverlayKind::CodePalette => Some(this.code_palette_search.focus.clone()),
                    TopOverlayKind::Dialog if this.active_dialog.is_none()
                        && this.workflow_document_picker_focus().is_some() => {
                        this.workflow_document_picker_search_focus()
                    }
                    TopOverlayKind::Dialog if this.active_dialog == Some(DialogState::RemoteDevice) => {
                        Some(this.device_dialog.initial_focus())
                    }
                    TopOverlayKind::Dialog if this.active_dialog == Some(DialogState::GenerateSshKey) => {
                        Some(this.ssh_ui.name.focus.clone())
                    }
                    TopOverlayKind::Dialog if this.active_dialog == Some(DialogState::CloneRepo) => {
                        Some(this.clone_url.focus.clone())
                    }
                    TopOverlayKind::Dialog
                        if this.active_dialog == Some(DialogState::CreateRecoveryBranch) =>
                    {
                        Some(this.recovery.branch_name.focus.clone())
                    }
                    _ => None,
                };
                if let Some(handle) = preferred.filter(|handle| allowed(handle)) {
                    window.focus(&handle, cx);
                } else {
                    window.focus(&container.unwrap_or_else(|| this.shell_focus.clone()), cx);
                }
            });
        });
    }

    /// 切换仓库切换下拉的展开/收起；展开时菜单固定在触发器按钮正下方（按记录的锚点定位）。
    pub(crate) fn toggle_repo_switcher(&mut self, window: &Window) {
        if self.repo_switcher_menu.is_some() {
            self.close_repo_switcher();
            return;
        }
        // 仓库切换与窄窗导航覆盖层互斥。
        self.context_navigator_overlay_open = false;
        // 展开时同步加载最近仓库列表（SQLite 本地查询 < 1ms），渲染时纯读缓存。
        self.repo_switcher_recent = self.storage.load_recent_repos().unwrap_or_default();
        self.remote_workspaces.recent = self.storage.load_remote_recent().unwrap_or_default();
        let viewport_size = window.viewport_size();
        // 锚点由触发器 paint 时记录；首帧尚未记录时回退到视口左上角。
        let (x, y) = self
            .repo_switcher_anchor
            .map(|anchor| {
                repo_switcher_menu_origin(
                    &anchor,
                    f32::from(viewport_size.width),
                    f32::from(viewport_size.height),
                )
            })
            .unwrap_or((MENU_VIEWPORT_MARGIN, MENU_VIEWPORT_MARGIN));
        self.repo_switcher_menu = Some(RepoSwitcherMenu { x, y });
        // 搜索框常驻顶部；每次打开清掉上一次的搜索词。
        self.repo_switcher_search.clear();
    }

    pub(crate) fn close_repo_switcher(&mut self) {
        self.repo_switcher_menu = None;
        self.repo_switcher_search.clear();
    }

    /// 是否有任一弹出菜单（仓库切换下拉、各类右键菜单、编码菜单）或窄窗导航覆盖层打开。
    /// 弹层没有全屏遮罩，期间分栏分割线等底层交互应暂停，避免抢走弹层边缘的点击。
    pub(crate) fn any_popup_menu_open(&self) -> bool {
        self.context_navigator_overlay_open
            || self.repo_switcher_menu.is_some()
            || self.branch_context_menu.is_some()
            || self.remote_context_menu.is_some()
            || self.change_context_menu.is_some()
            || self.file_path_context_menu.is_some()
            || self.credential_context_menu.is_some()
            || self.tag_context_menu.is_some()
            || self.stash_context_menu.is_some()
            || self.commit_graph.branch_menu_open
            || self.commit_context_menu.is_some()
            || self.workflow_template_context_menu.is_some()
            || self.encoding_menu_target.is_some()
            || self.workflow_editor_menu_open()
    }

    // ── 右键菜单键盘模型（R6） ────────────────────────────────────────

    /// 是否有支持键盘模型的右键菜单打开（九类上下文菜单）。
    ///
    /// 仓库切换下拉、编码菜单、图谱分支下拉、编辑器步骤下拉与窄窗导航
    /// 覆盖层有自己的输入/键盘语义，不进这套模型。
    pub(crate) fn tracked_context_menu_open(&self) -> bool {
        self.branch_context_menu.is_some()
            || self.remote_context_menu.is_some()
            || self.change_context_menu.is_some()
            || self.file_path_context_menu.is_some()
            || self.credential_context_menu.is_some()
            || self.tag_context_menu.is_some()
            || self.stash_context_menu.is_some()
            || self.commit_context_menu.is_some()
            || self.workflow_template_context_menu.is_some()
    }

    /// 关闭全部受跟踪的右键菜单（互斥，同时只开一个）并归还焦点。
    fn close_tracked_context_menus(&mut self) {
        self.branch_context_menu = None;
        self.remote_context_menu = None;
        self.change_context_menu = None;
        self.file_path_context_menu = None;
        self.credential_context_menu = None;
        self.tag_context_menu = None;
        self.stash_context_menu = None;
        self.commit_context_menu = None;
        self.workflow_template_context_menu = None;
        self.request_overlay_focus_restore();
    }

    /// 右键菜单键盘模型：↑/↓ 循环选择（跳过禁用项）、Enter 执行选中项。
    /// 返回 true 表示按键已消费。Esc 不走这里——根层统一关闭路由
    /// （`dismiss_topmost_cancellable_overlay`）负责。
    pub(crate) fn handle_context_menu_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if !self.tracked_context_menu_open() || self.top_overlay_kind() != TopOverlayKind::PopupMenu {
            return false;
        }
        match key {
            "up" => {
                self.move_context_menu_selection(-1);
                true
            }
            "down" => {
                self.move_context_menu_selection(1);
                true
            }
            "enter" => self.activate_context_menu_selection(cx),
            _ => false,
        }
    }

    /// 登记一个右键菜单条目的键盘动作（渲染时与视觉条目同序调用），
    /// 返回该条目当前是否被选中（供高亮）。菜单身份变化时重置
    /// 动作表与选中；打开菜单不预选，鼠标或方向键再确定选中项。
    pub(crate) fn register_context_menu_action(
        &self,
        menu_id: &str,
        id: &str,
        enabled: bool,
        action: Rc<dyn Fn(&mut RepositoryView, &mut Context<RepositoryView>)>,
    ) -> bool {
        let mut keyboard = self.context_menu_keyboard.borrow_mut();
        if keyboard.menu_id.as_deref() != Some(menu_id) {
            keyboard.menu_id = Some(menu_id.to_string());
            keyboard.actions.clear();
            keyboard.selected = None;
        }
        let index = keyboard.actions.len();
        keyboard.actions.push(ContextMenuKeyAction {
            id: id.to_string(),
            enabled,
            action,
        });
        keyboard.selected == Some(index) && enabled
    }

    /// 每次打开菜单都丢弃上一次的选择；同类菜单换目标也算新菜单。
    pub(crate) fn reset_context_menu_selection(&self) {
        let mut keyboard = self.context_menu_keyboard.borrow_mut();
        keyboard.menu_id = None;
        keyboard.selected = None;
        keyboard.actions.clear();
    }

    /// 鼠标经过条目时同步键盘选中，确保菜单中只有一处高亮。
    pub(crate) fn select_context_menu_action(&self, menu_id: &str, id: &str) -> bool {
        let mut keyboard = self.context_menu_keyboard.borrow_mut();
        if keyboard.menu_id.as_deref() != Some(menu_id) {
            return false;
        }
        let Some(index) = keyboard
            .actions
            .iter()
            .position(|action| action.id == id && action.enabled)
        else {
            return false;
        };
        if keyboard.selected == Some(index) {
            return false;
        }
        keyboard.selected = Some(index);
        true
    }

    /// 选中失效（未选 / 指向禁用项）时吸附到首个可用条目。
    fn snap_context_menu_selection(&self) {
        let mut keyboard = self.context_menu_keyboard.borrow_mut();
        let valid = keyboard
            .selected
            .and_then(|selected| keyboard.actions.get(selected))
            .is_some_and(|action| action.enabled);
        if !valid {
            keyboard.selected = keyboard.actions.iter().position(|action| action.enabled);
        }
    }

    /// ↑/↓ 移动键盘选中：只在可用条目间循环（分隔线不登记、禁用项跳过）。
    fn move_context_menu_selection(&mut self, delta: i32) {
        let mut keyboard = self.context_menu_keyboard.borrow_mut();
        let selectable: Vec<usize> = keyboard
            .actions
            .iter()
            .enumerate()
            .filter(|(_, action)| action.enabled)
            .map(|(index, _)| index)
            .collect();
        let count = selectable.len();
        if count == 0 {
            return;
        }
        let current = keyboard
            .selected
            .and_then(|selected| selectable.iter().position(|index| *index == selected));
        let next = match current {
            Some(position) => (position as i32 + delta).rem_euclid(count as i32) as usize,
            // 尚未选中：↓ 取首个、↑ 取末个。
            None if delta >= 0 => 0,
            None => count - 1,
        };
        keyboard.selected = Some(selectable[next]);
    }

    /// Enter 执行键盘选中的条目：先关菜单再执行（执行可能开对话框），
    /// 与鼠标点击后各动作自关菜单等效。禁用项/无选中不执行。
    fn activate_context_menu_selection(&mut self, cx: &mut Context<Self>) -> bool {
        self.snap_context_menu_selection();
        let (action, executed_id) = {
            let keyboard = self.context_menu_keyboard.borrow();
            match keyboard
                .selected
                .and_then(|selected| keyboard.actions.get(selected))
                .filter(|action| action.enabled)
            {
                Some(action) => (Some(action.action.clone()), action.id.clone()),
                None => (None, String::new()),
            }
        };
        let Some(action) = action else {
            return false;
        };
        self.close_tracked_context_menus();
        tracing::debug!(target: "khaslana::ui", "右键菜单键盘执行条目：{executed_id}");
        action(self, cx);
        cx.notify();
        true
    }

    pub(crate) fn toggle_sidebar_section(&mut self, section: SidebarSection) {
        self.close_popups();
        self.sidebar_sections.toggle(section);
    }

    pub(crate) fn close_dialog(&mut self) {
        if self.active_dialog == Some(DialogState::WikiIndexPrompt) { self.cancel_wiki_entry(); }
        if self.active_dialog == Some(DialogState::ConfirmWindowClose) {
            self.cancel_window_close();
            return;
        }
        #[cfg(windows)]
        if let Some(DialogState::ConfirmInitDirectory { request_id, .. }) = self.active_dialog {
            self.cancel_init_directory(request_id);
            self.active_dialog = None;
            self.request_overlay_focus_restore();
            return;
        }
        // 克隆弹窗关闭语义按任务状态分流：进行中关闭 = 取消克隆；
        // 失败后关闭 = 放弃重试，清理残留并留在原仓库。
        if self.active_dialog == Some(DialogState::CloneRepo)
            && let Some(task) = self.clone_task.as_ref()
        {
            match task.phase {
                repository_clone::ClonePhase::Running => {
                    self.cancel_clone();
                    return;
                }
                repository_clone::ClonePhase::Failed => {
                    self.dismiss_failed_clone();
                    // 继续走常规关闭（置空 active_dialog、恢复焦点）。
                }
            }
        }
        if self.active_dialog == Some(DialogState::RemoteDevice) {
            if self.device_dialog.cancel_remove() {
                self.request_overlay_focus_restore();
                return;
            }
            self.cancel_device_dialog_task();
            self.device_dialog.clear();
        }
        if self.active_dialog == Some(DialogState::GenerateSshKey) {
            self.close_ssh_key_form();
            return;
        }
        if let Some(DialogState::VerifySshHost { challenge_id }) = self.active_dialog.clone() {
            self.respond_ssh_host_challenge(challenge_id, false);
            return;
        }
        if matches!(self.active_dialog, Some(DialogState::CredentialForm { .. })) {
            self.close_credential_form();
            self.request_overlay_focus_restore();
            return;
        }
        // 如果没有 active_dialog 但设置中心打开，关闭设置中心。
        if self.active_dialog.is_none() && self.settings_center.is_some() {
            self.close_settings_center();
            return;
        }
        // 工作流编辑器有独立的状态清理（草稿、挂起编辑、动态字段宿主）：
        // 只置空 active_dialog 会残留 workflow_editor，让动态宿主继续存活、
        // 后台 AI 结果回填到已隐藏的编辑器。Esc 与关闭按钮走同一清理。
        if matches!(self.active_dialog, Some(DialogState::WorkflowEditor)) {
            self.close_workflow_editor();
            return;
        }
        let closing_submodule_manager = self.active_dialog == Some(DialogState::SubmoduleManager);
        if self.active_dialog == Some(DialogState::CreateRecoveryBranch) {
            self.close_recovery_dialog();
        }
        self.active_dialog = None;
        self.remote_branch_operation.branch_dropdown_open = false;
        self.remote_branch_search.clear();
        self.credential_context_menu = None;
        if closing_submodule_manager {
            self.submodule_dialog.invalidate();
        }
        self.last_error = None;
        self.request_overlay_focus_restore();
    }

    fn request_window_close(&mut self) {
        if self.active_dialog == Some(DialogState::ConfirmWindowClose) {
            return;
        }
        // 关闭确认临时覆盖已有弹窗；用户取消时恢复，避免丢失尚未保存的表单。
        let previous_dialog = self.active_dialog.take();
        self.close_popups();
        self.dialog_before_window_close = previous_dialog;
        self.active_dialog = Some(DialogState::ConfirmWindowClose);
        self.last_error = None;
    }

    pub(crate) fn cancel_window_close(&mut self) {
        self.active_dialog = window_close_dialog_to_restore(
            self.dialog_before_window_close.take(),
            self.recovery.has_dialog(),
        );
        self.last_error = None;
        // 关闭确认收回后焦点停在已消失的确认按钮上，移回对话框焦点圈。
        self.request_overlay_focus_restore();
    }

    pub(crate) fn should_close_window(&mut self) -> bool {
        if self.exit_requested {
            return true;
        }
        self.request_window_close();
        false
    }

    pub(crate) fn exit_application(&mut self, cx: &mut Context<Self>) {
        self.exit_requested = true;
        self.dialog_before_window_close = None;
        cx.quit();
    }

    pub(crate) fn minimize_to_tray(&mut self, window: &Window, cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            let result = self
                .tray
                .as_mut()
                .ok_or_else(|| {
                    self.tray_error
                        .clone()
                        .unwrap_or_else(|| khaslana::ui_i18n::text(messages::SYSTEM_TRAY_UNAVAILABLE).to_string())
                })
                .and_then(|tray| tray.hide_window(window));
            match result {
                Ok(()) => {
                    if matches!(self.dialog_before_window_close,
                        Some(DialogState::RemoteDevice | DialogState::VerifySshHost { .. }))
                    {
                        // 托盘隐藏不丢弃待确认的主机指纹，也不让设备任务失去所属表单。
                        self.cancel_window_close();
                    } else {
                        self.active_dialog = None;
                        self.dialog_before_window_close = None;
                        self.last_error = None;
                    }
                }
                Err(error) => {
                    self.last_error = Some(error);
                    self.notify_error(khaslana::ui_i18n::text(messages::CANNOT_MINIMIZE_TO_THE_SYSTEM_TRAY), cx);
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = window;
            self.last_error = Some(khaslana::ui_i18n::encode(messages::MINIMIZING_TO_THE_SYSTEM_TRAY_IS_NOT_SUPPORTED_ON_THIS, &[]));
            self.notify_error(khaslana::ui_i18n::text(messages::CANNOT_MINIMIZE_TO_THE_SYSTEM_TRAY), cx);
        }
    }

    #[cfg(windows)]
    pub(crate) fn attach_window_to_tray(&mut self, window: &Window) {
        match tray::MainWindow::attach(window) {
            Ok(handle) => self.main_window = Some(handle),
            Err(error) => {
                self.tray = None;
                self.tray_error = Some(error);
            }
        }
    }

    #[cfg(not(windows))]
    pub(crate) fn attach_window_to_tray(&mut self, _window: &Window) {}

    #[cfg(windows)]
    pub(crate) fn show_main_window(&mut self) {
        if let Some(window) = &self.main_window {
            window.show();
        }
        // 隐藏期间任务栏按钮可能被重建，恢复窗口时清缓存重发。
        self.invalidate_taskbar_progress();
        self.sync_taskbar_progress();
    }

    pub(crate) fn handle_tray_action(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        {
            let action = self.tray.as_ref().and_then(|tray| tray.next_action());
            match action {
                Some(tray::TrayAction::Show) => self.show_main_window(),
                Some(tray::TrayAction::Exit) => self.exit_application(cx),
                None => {}
            }
        }
        #[cfg(not(windows))]
        let _ = cx;
    }

    pub(crate) fn close_credential_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.credential_context_menu.is_some() {
            self.credential_context_menu = None;
            cx.notify();
        }
    }

    /// 打开设置中心，默认显示凭据管理分类。
    pub(crate) fn open_settings_center(&mut self) {
        self.close_popups();
        self.settings_center_generation = self.settings_center_generation.wrapping_add(1);
        self.apply_settings_category(SettingsCategory::Credentials);
    }

    /// 通知气泡「点击查看更新」的直达入口：打开设置中心并定位到更新设置页。
    pub(crate) fn open_update_settings_center(&mut self) {
        self.close_popups();
        self.settings_center_generation = self.settings_center_generation.wrapping_add(1);
        self.settings_center = Some(SettingsCategory::Update);
    }

    /// 设置中心的分类键盘导航：按固定顺序循环切换（↑ 上一个、↓ 下一个）。
    ///
    /// 焦点停在 overlay 容器时用 ↑/↓ 快速切换分类；焦点进入搜索框或
    /// 内容控件后，方向键归控件自身语义。
    pub(crate) fn cycle_settings_category(&mut self, forward: bool) {
        let order = crate::settings_center::SETTINGS_CATEGORY_ORDER;
        let current = self
            .settings_center
            .map(crate::settings_center::settings_page_index)
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % order.len()
        } else {
            (current + order.len() - 1) % order.len()
        };
        self.select_settings_category(order[next]);
    }

    /// 切换设置中心的分类。
    pub(crate) fn select_settings_category(&mut self, category: SettingsCategory) {
        // Kit 原版 Settings 只在创建时读取默认页；程序选页要换一个实例 ID。
        self.settings_center_generation = self.settings_center_generation.wrapping_add(1);
        self.apply_settings_category(category);
    }

    /// Kit 侧栏或搜索已自行切页时只同步业务状态，保留搜索与侧栏宽度。
    pub(crate) fn apply_settings_category(&mut self, category: SettingsCategory) {
        self.settings_center = Some(category);
        match category {
            SettingsCategory::Credentials => {
                self.reload_credential_records(khaslana::ui_i18n::encode(messages::CREDENTIAL_LIST_LOADED, &[]));
            }
            SettingsCategory::Ssh => self.reload_ssh_keys(),
            SettingsCategory::GitConfig => {
                self.reload_git_config();
            }
            SettingsCategory::Proxy => {
                self.reset_proxy_form_from_settings();
            }
            SettingsCategory::Ai => {
                // 同一设置会话中切换到 Wiki 或语言设置再返回，保留连接草稿及校验状态。
                if !self.ai_extensions.form_initialized {
                    self.reset_ai_form_from_settings();
                    self.ai_extensions.tab = ai_extensions_view::AiSettingsTab::Connection;
                    self.ai_extensions.form_initialized = true;
                }
                self.refresh_ai_extensions();
            }
            SettingsCategory::Wiki => self.wiki_ai_form.open_split(),
            SettingsCategory::ExternalMerge => {
                self.reset_external_merge_form_from_settings();
            }
            SettingsCategory::CodeIndex => {
                self.refresh_code_index_stats();
            }
            #[cfg(windows)]
            SettingsCategory::SystemIntegration => self.read_explorer_menu(),
            SettingsCategory::Theme
            | SettingsCategory::Update
            | SettingsCategory::Shortcuts
            | SettingsCategory::About => {}
        }
    }

    /// 关闭设置中心。
    pub(crate) fn close_settings_center(&mut self) {
        if self.settings_center.is_some() {
            self.request_overlay_focus_restore();
        }
        self.settings_center = None;
        self.ai_extensions.form_initialized = false;
        self.wiki_ai_form.close();
        // 关闭设置中心时清掉可能残留的「保存并继续」待处理冲突路径，
        // 等价于原外部合并「取消」按钮的清理职责。
        external_merge_view::clear_pending_external_merge_path();
    }

    /// 设置页保存后按 `last_error` 提示成功/失败（各 save 失败置 Some、成功置 None）。
    /// 成功不关闭页面，失败把具体错误带进 toast。
    pub(crate) fn notify_settings_save(
        &mut self,
        success_msg: impl Into<gpui::SharedString>,
        cx: &mut Context<Self>,
    ) {
        if let Some(err) = self.last_error.clone() {
            self.notify_error(err, cx);
        } else {
            self.notify_success(success_msg, cx);
        }
    }

    pub(crate) fn open_credential_manager(&mut self) {
        self.open_settings_center();
        self.select_settings_category(SettingsCategory::Credentials);
    }

    pub(crate) fn reset_proxy_form_from_settings(&mut self) {
        let custom = self.proxy_settings.custom.normalized();
        self.proxy_mode = self.proxy_settings.mode;
        self.proxy_http_url.set_value(custom.http_proxy);
        self.proxy_https_url.set_value(custom.https_proxy);
        self.proxy_socks5_url.set_value(custom.socks5_proxy);
        self.proxy_exclusions.set_value(self.proxy_settings.exclusions.clone());
    }

    pub(crate) fn proxy_form_settings(&self) -> NetworkProxySettings {
        NetworkProxySettings {
            mode: self.proxy_mode,
            exclusions: self.proxy_exclusions.value.clone(),
            custom: CustomProxySettings {
                http_proxy: self.proxy_http_url.value.trim().to_string(),
                https_proxy: self.proxy_https_url.value.trim().to_string(),
                socks5_proxy: self.proxy_socks5_url.value.trim().to_string(),
            },
        }
    }

    pub(crate) fn set_proxy_mode(&mut self, mode: NetworkProxyMode) {
        self.proxy_mode = mode;
        self.last_error = None;
    }

    pub(crate) fn save_network_proxy_settings(&mut self) {
        let settings = self.proxy_form_settings();
        if let Err(err) = settings.validate() {
            self.last_error = Some(repository_operations::repository_open_error(err));
            return;
        }
        if !self.apply_proxy_settings(settings) {
            return;
        }
        self.status = khaslana::ui_i18n::encode(messages::PROXY_SETTINGS_SAVED, &[]);
        self.last_error = None;
    }

    pub(crate) fn open_external_merge_settings(&mut self) {
        self.open_settings_center();
        self.select_settings_category(SettingsCategory::ExternalMerge);
        self.status = khaslana::ui_i18n::encode(messages::MERGE_TOOL_SETTINGS_OPENED, &[]);
        self.last_error = None;
    }

    pub(crate) fn reset_external_merge_form_from_settings(&mut self) {
        self.external_merge_enabled_form = self.external_merge_settings.enabled;
        self.external_merge_auto_open_form = self.external_merge_settings.auto_open_intellij;
        self.external_merge_intellij_path
            .set_value(self.external_merge_settings.normalized_intellij_path());
        self.external_merge_detection = None;
    }

    pub(crate) fn external_merge_form_settings(&self) -> ExternalMergeSettings {
        ExternalMergeSettings {
            enabled: self.external_merge_enabled_form,
            auto_open_intellij: self.external_merge_auto_open_form,
            intellij_path: self.external_merge_intellij_path.value.trim().to_string(),
        }
    }

    pub(crate) fn set_external_merge_enabled_form(&mut self, enabled: bool) {
        self.external_merge_enabled_form = enabled;
        if !enabled {
            self.external_merge_auto_open_form = false;
        }
        self.last_error = None;
    }

    pub(crate) fn set_external_merge_auto_open_form(&mut self, enabled: bool) {
        self.external_merge_auto_open_form = enabled;
        if enabled {
            self.external_merge_enabled_form = true;
        }
        self.last_error = None;
    }

    pub(crate) fn test_external_merge_settings_from_form(&mut self) {
        let settings = self.external_merge_form_settings();
        match khaslana::external_merge::resolve_intellij_idea_command_with_settings(&settings) {
            Ok(path) => {
                self.external_merge_detection = Some((settings.clone(), true));
                self.external_merge_settings = settings;
                self.save_external_merge_settings();
                self.status = khaslana::ui_i18n::encode(messages::INTELLIJ_IDEA_FOUND, &[("arg0", &(path.display()).to_string())]);
                self.last_error = None;
            }
            Err(err) => {
                self.external_merge_detection = Some((settings, false));
                self.status = khaslana::ui_i18n::encode(messages::INTELLIJ_IDEA_DETECTION_FAILED, &[]);
                self.last_error = Some(err.to_string());
            }
        }
    }

    // ── 更新方法 ──────────────────────────────────────────────────────────

    pub(crate) fn start_update_check(&mut self, trigger: UpdateCheckTrigger) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        // 周期静默检查不写任何可见状态（无新版本/失败就静默）；
        // 启动/手动检查维持状态栏反馈与错误复位。
        if trigger != UpdateCheckTrigger::Periodic {
            self.update_error = None;
            self.status = khaslana::ui_i18n::encode(messages::CHECKING_FOR_UPDATES, &[]);
        }

        let tx = self.tx.clone();
        let preferences = self.update_preferences.clone();
        let proxy_settings = self.proxy_settings.clone();
        self.tasks.spawn(TaskKind::Long, move || {
            let sources = update::manifest_sources_for(&preferences);
            match update::check_for_update(&sources, &preferences, &proxy_settings) {
                Ok(UpdateCheckResult::UpdateAvailable { manifest, asset }) => {
                    send_ui_event(
                        &tx,
                        UiEvent::UpdateCheckFinished {
                            manifest: Arc::new(manifest),
                            asset,
                            trigger,
                        },
                    );
                }
                Ok(UpdateCheckResult::UpToDate) => {
                    send_ui_event(
                        &tx,
                        UiEvent::UpdateCheckFailed {
                            error: khaslana::ui_i18n::encode(messages::YOU_ARE_UP_TO_DATE, &[]),
                            trigger,
                        },
                    );
                }
                Ok(UpdateCheckResult::SkippedVersion) => {
                    // 用户跳过了此版本，静默忽略
                    send_ui_event(
                        &tx,
                        UiEvent::UpdateCheckFailed {
                            error: String::new(),
                            trigger,
                        },
                    );
                }
                Err(err) => {
                    send_ui_event(
                        &tx,
                        UiEvent::UpdateCheckFailed {
                            error: err.to_string(),
                            trigger,
                        },
                    );
                }
            }
        });
    }

    pub(crate) fn start_update_download(&mut self) {
        let Some(manifest) = self.available_update.clone() else {
            return;
        };
        let asset = manifest.platforms.get("windows-x86_64").cloned();
        let Some(asset) = asset else {
            self.update_error = Some(khaslana::ui_i18n::encode(messages::DOWNLOAD_INFORMATION_IS_MISSING, &[]));
            return;
        };
        self.update_downloading = true;
        self.update_download_progress = None;
        self.update_error = None;
        self.status = khaslana::ui_i18n::encode(messages::DOWNLOADING_UPDATE, &[]);

        let tx = self.tx.clone();
        let config_dir = khaslana::default_database_path()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let proxy_settings = self.proxy_settings.clone();

        self.tasks.spawn(TaskKind::Long, move || {
            // 进度回调：发送 UpdateDownloadProgress 事件
            let on_progress = |downloaded: u64, total: u64| {
                let _ = tx.try_send(UiEvent::UpdateDownloadProgress { downloaded, total });
            };

            // 下载
            match update::download_update(&asset, &config_dir, &proxy_settings, Some(&on_progress))
            {
                Ok((zip_path, computed_sha256)) => {
                    // SHA-256 校验
                    if computed_sha256 != asset.sha256 {
                        send_ui_event(
                            &tx,
                            UiEvent::UpdateInstallFailed {
                                error: khaslana::ui_i18n::encode(messages::UPDATE_PACKAGE_SHA_VERIFICATION_FAILED_THE_FILE_MAY_HAVE_BEEN, &[]),
                            },
                        );
                        return;
                    }
                    // 解压 staging
                    let version = manifest.version.clone();
                    match update::prepare_staging(&zip_path, &version, &config_dir) {
                        Ok(staging_dir) => {
                            send_ui_event(
                                &tx,
                                UiEvent::UpdateReadyToInstall {
                                    staging_dir,
                                    manifest,
                                },
                            );
                        }
                        Err(err) => {
                            send_ui_event(
                                &tx,
                                UiEvent::UpdateInstallFailed {
                                    error: khaslana::ui_i18n::encode_with_messages(messages::COULD_NOT_EXTRACT_THE_UPDATE_PACKAGE, &[], &[("err", &err.to_string())]),
                                },
                            );
                        }
                    }
                }
                Err(err) => {
                    send_ui_event(
                        &tx,
                        UiEvent::UpdateInstallFailed {
                            error: khaslana::ui_i18n::encode_with_messages(messages::COULD_NOT_DOWNLOAD_THE_UPDATE_PACKAGE, &[], &[("err", &err.to_string())]),
                        },
                    );
                }
            }
        });
    }

    pub(crate) fn install_update(
        &mut self,
        staging_dir: &Path,
        _version: &str,
        cx: &mut Context<Self>,
    ) {
        // 检查写入权限
        let current_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("klado.exe"));
        let exe_dir = current_exe
            .parent()
            .unwrap_or_else(|| Path::as_ref(Path::new(".")));

        // 尝试在 exe 目录创建临时文件来验证写入权限
        let test_file = exe_dir.join(".klado_update_test");
        let writable = fs::File::create(&test_file).is_ok();
        let _ = fs::remove_file(&test_file);

        if !writable {
            let version = self
                .available_update
                .as_ref()
                .map(|m| m.version.clone())
                .unwrap_or_default();
            self.active_dialog = Some(DialogState::UpdateNoWritePermission { version });
            return;
        }

        // 构造 updater 命令
        let new_exe = staging_dir.join("khaslana.exe");
        let new_updater = staging_dir.join("khaslana_updater.exe");
        let config_dir = khaslana::default_database_path()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let backup_dir = config_dir.join("updates").join("backup");
        let pid = std::process::id();

        // 先转为字符串，避免 Command::new move PathBuf 后无法引用
        let new_exe_str = new_exe.to_string_lossy().to_string();
        let new_updater_str = new_updater.to_string_lossy().to_string();
        let current_exe_str = current_exe.to_string_lossy().to_string();
        let backup_dir_str = backup_dir.to_string_lossy().to_string();
        let pid_str = pid.to_string();

        if let Err(err) = Command::new(&new_updater_str)
            .args([
                "--pid",
                &pid_str,
                "--target-exe",
                &current_exe_str,
                "--new-exe",
                &new_exe_str,
                "--new-updater",
                &new_updater_str,
                "--backup-dir",
                &backup_dir_str,
                "--restart",
            ])
            .spawn()
        {
            // updater 启动失败（杀软拦截、staging 目录被清理等）：留在当前
            // 版本并提示，不退出应用——静默退出会让用户误以为更新已安装。
            self.active_dialog = None;
            self.update_error = Some(khaslana::ui_i18n::encode_with_messages(messages::COULD_NOT_START_THE_UPDATER, &[], &[("err", &err.to_string())]));
            self.status = khaslana::ui_i18n::encode(messages::UPDATE_FAILED, &[]);
            self.notify_toast(
                AppToastKind::Error,
                khaslana::ui_i18n::format(messages::COULD_NOT_START_THE_UPDATER_THE_CURRENT_VERSION_HAS_BEEN, &[("err", &khaslana::ui_i18n::resolve(&err.to_string()))]),
                cx,
            );
            return;
        }

        std::process::exit(0);
    }

    pub(crate) fn skip_version(&mut self, version: &str) {
        self.update_preferences.skipped_version = Some(version.to_string());
        self.save_update_preferences();
        self.active_dialog = None;
    }

    pub(crate) fn clear_skipped_version(&mut self) {
        self.update_preferences.skipped_version = None;
        self.save_update_preferences();
        self.status = khaslana::ui_i18n::encode(messages::SKIPPED_VERSION_CLEARED, &[]);
    }

    pub(crate) fn save_update_preferences(&self) {
        if let Err(err) = self
            .storage
            .save_update_preferences(&self.update_preferences)
        {
            tracing::warn!("update preferences write skipped: {err}");
        }
    }

    pub(crate) fn reset_ai_form_from_settings(&mut self) {
        self.ai_extensions.save_error = None;
        self.ai_enabled_form = self.ai_settings.enabled;
        self.ai_base_url
            .set_value(self.ai_settings.base_url.clone());
        self.ai_api_key.set_value(self.ai_settings.api_key.clone());
        self.ai_model.set_value(self.ai_settings.model.clone());
        self.ai_api_type_form = self.ai_settings.api_type;
        self.ai_advanced_expanded = false;
        self.ai_temperature.set_value(self.ai_settings.temperature.to_string());
        self.ai_max_tokens.set_value(self.ai_settings.max_tokens.to_string());
        self.ai_request_timeout.set_value(self.ai_settings.request_timeout_secs.to_string());
        self.ai_reasoning_effort.set_value(self.ai_settings.reasoning_effort.clone().unwrap_or_default());
    }

    pub(crate) fn ai_form_settings(&self) -> Result<AiProviderSettings, String> {
        let mut settings = self.ai_settings.clone();
        settings.enabled = self.ai_enabled_form;
        settings.api_type = self.ai_api_type_form;
        settings.base_url = self.ai_base_url.value.trim().to_string();
        settings.api_key = self.ai_api_key.value.trim().to_string();
        settings.model = self.ai_model.value.trim().to_string();
        crate::ai_settings_page::state::parse_form_settings(settings,
            &self.ai_temperature.value, &self.ai_max_tokens.value,
            &self.ai_request_timeout.value, &self.ai_reasoning_effort.value)
    }

    pub(crate) fn set_ai_enabled_form(&mut self, enabled: bool) {
        self.ai_enabled_form = enabled;
        self.ai_extensions.save_error = None;
        self.last_error = None;
    }

    pub(crate) fn save_ai_provider_settings_from_form(&mut self) -> bool {
        let settings = match self.ai_form_settings() {
            Ok(settings) => settings,
            Err(error) => {
                self.ai_extensions.save_error = Some(error.clone());
                self.last_error = Some(error);
                return false;
            }
        };
        // 允许先启用 AI，再进入扩展页配置。模型调用仍由 is_usable 校验完整连接参数。
        if !settings.base_url.is_empty() || !settings.model.is_empty() {
            if let Err(err) = settings.validate() {
                self.ai_extensions.save_error = Some(err.to_string());
                self.last_error = Some(err.to_string());
                return false;
            }
        }
        if let Err(err) = self.storage.save_ai_provider_settings(&settings) {
            self.ai_extensions.save_error = Some(khaslana::ui_i18n::encode_with_messages(messages::COULD_NOT_SAVE_AI_SETTINGS, &[], &[("err", &err.to_string())]));
            self.last_error = Some(khaslana::ui_i18n::encode_with_messages(messages::COULD_NOT_SAVE_AI_SETTINGS, &[], &[("err", &err.to_string())]));
            return false;
        }
        self.invalidate_wiki_service_if_changed(&settings);
        self.ai_settings = settings;
        self.status = khaslana::ui_i18n::encode(messages::AI_SETTINGS_SAVED, &[]);
        self.last_error = None;
        self.ai_extensions.save_error = None;
        true
    }

    pub(crate) fn test_network_proxy_settings(&mut self) {
        if self.busy || self.global_busy_tab.is_some() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::AN_OPERATION_IS_ALREADY_RUNNING, &[]));
            return;
        }
        let Some(tab_id) = self.active_tab_id() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        };
        let Some(remote) = self.current_remote() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::THE_REPOSITORY_HAS_NO_REMOTES_CANNOT_TEST_THE_PROXY, &[]));
            return;
        };
        let settings = self.proxy_form_settings();
        if let Err(err) = settings.validate() {
            self.last_error = Some(repository_operations::repository_open_error(err));
            return;
        }
        self.begin_global_test_busy(&khaslana::ui_i18n::encode(messages::TESTING_PROXY_CONNECTION, &[]));
        // Git 和凭据刷新共用一份草稿，不更新正在使用的设置和设备会话。
        let service = self.service_with_proxy(tab_id, settings);
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Long, move || {
            let result = GitService::open_repository(repo_path)
                .and_then(|repo| service.test_proxy(&repo, &RemoteName::new(remote)));
            let event = match result {
                Ok(route) => UiEvent::ProxyTestFinished {
                    message: khaslana::ui_i18n::encode_with_messages(
                        messages::PROXY_TEST_PASSED, &[], &[("route", &route)],
                    ),
                },
                Err(err) => UiEvent::OperationFailed {
                    tab_id: None,
                    error: repository_operations::repository_open_error(err),
                },
            };
            send_ui_event(&tx, event);
        });
    }
}

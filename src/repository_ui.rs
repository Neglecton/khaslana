//! RepositoryView 的通用输入、菜单、差异与状态渲染。

#[path = "repository_ui_resources.rs"]
mod messages;

use crate::*;
use crate::ui::components::icon_button;
use gpui_kit::base::{Button as BaseButton, FocusTrapElement};
use gpui_kit::component::{Disableable, Sizable, Size, status_bar::StatusBar, switch::Switch};

impl RepositoryView {
    pub(crate) fn credential_scope_button(
        &self,
        label: &'static str,
        scope: CredentialScope,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.credential_scope == scope;
        segmented_button(format!("credential-scope-{label}"), selected, enabled)
            .on_click(cx.listener(move |this, _event, _window, cx| {
                if enabled {
                    this.credential_scope = scope;
                    cx.notify();
                }
            }))
            .child(label)
    }

    pub(crate) fn credential_kind_button(
        &self,
        label: &'static str,
        mode: CredentialFormMode,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.credential_form_mode == mode;
        segmented_button(format!("credential-kind-{label}"), selected, true)
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.set_credential_form_mode(mode);
                cx.notify();
            }))
            .child(label)
    }

    /// 受控滑块开关（Kit Switch）：点击或键盘（Tab 聚焦 + Enter/Space）激活后
    /// 经 `on_change` 回传**请求值**，由调用方写回状态。
    ///
    /// Kit 的 Switch 是受控组件：`on_change` 只携带请求值，不替调用方落状态；
    /// 且它在启用时不拦截冒泡，所以不要在同一元素的外层容器再挂同一动作
    /// （会双重触发）。需要「点文字也能切换」时给文字单独挂处理器。
    pub(crate) fn toggle_switch(
        &self,
        id: impl Into<gpui::ElementId>,
        checked: bool,
        disabled: bool,
        on_change: impl Fn(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Switch {
        Switch::new(id)
            .checked(checked)
            .disabled(disabled)
            .with_size(Size::Small)
            .on_change(cx.listener(move |this, next: &bool, window, cx| {
                on_change(this, *next, window, cx);
                cx.notify();
            }))
    }

    /// 「开关 + 文字」设置行：开关本体可交互，文字区独立可点，
    /// 两者都走同一个动作（互不重叠，不会双重触发）。
    pub(crate) fn toggle_row(
        &self,
        id: &'static str,
        label: &'static str,
        checked: bool,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_click = Rc::new(on_click);
        let label_click = on_click.clone();
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.toggle_switch(
                id,
                checked,
                false,
                move |this, _next, window, cx| on_click(this, window, cx),
                cx,
            ))
            .child(
                div()
                    .id(format!("{id}-label"))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        label_click(this, window, cx);
                        cx.notify();
                    }))
                    .child(label),
            )
    }

    /// 渲染字段输入框。M7 起全部字段（静态 + 工作流动态）均迁至 Kit，
    /// 宿主由 `ensure_kit_fields` 每帧建好（渲染期只有 `&self`，建不了实体）；
    /// 自绘回退路径已随旧控件一并删除——无宿主即编程错误，渲染空占位
    /// 而不是静默回退到第二套输入实现。
    pub(crate) fn input(
        &self,
        id: FieldId,
        compact: bool,
        _window: &Window,
        _cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let Some(field) = self.kit_field(id) else {
            debug_assert!(
                false,
                "FieldId {id:?} 没有 Kit 输入宿主（ensure_kit_fields 未覆盖）"
            );
            return div().into_any_element();
        };
        let blocked = (self.active_operation_blocker_message().is_some()
            && !self.operation_blocker_allows_text_field(id))
            || (id == FieldId::RecoveryBranchName && self.recovery.has_operation());
        field.render(compact, blocked, id == FieldId::AiApiKey)
    }

    pub(crate) fn is_field_multiline(&self, id: FieldId) -> bool {
        let workflow_multiline = match id {
            FieldId::WorkflowInput(index) => self.workflow_state.inputs.get(index)
                .is_some_and(|input| input.definition.kind == khaslana::WorkflowInputKind::Textarea),
            FieldId::WorkflowEditor(workflow_editor::WorkflowEditorFieldId::InputPart { index, part: workflow_editor::WorkflowInputPart::Default }) =>
                self.workflow_editor_input_kind(index) == Some(khaslana::WorkflowInputKind::Textarea),
            _ => false,
        };
        workflow_multiline || Self::is_multiline_field(id)
    }

    pub(crate) fn is_multiline_field(id: FieldId) -> bool {
        matches!(
            id,
            FieldId::CommitMessage
                | FieldId::TagMessage
                | FieldId::AiMcpArgs
                | FieldId::ProxyExclusions
                // 工作流模板 AI 功能需求描述（编辑器弹窗内多行输入）。
                | FieldId::WorkflowEditor(workflow_editor::WorkflowEditorFieldId::AiDescription)
                | FieldId::WorkflowEditor(workflow_editor::WorkflowEditorFieldId::StepParam {
                    slot: workflow_editor::WorkflowStepSlot::Arguments
                        | workflow_editor::WorkflowStepSlot::ToolArguments
                        | workflow_editor::WorkflowStepSlot::Script
                        | workflow_editor::WorkflowStepSlot::JsInput
                        | workflow_editor::WorkflowStepSlot::Task
                        | workflow_editor::WorkflowStepSlot::Tools,
                    ..
                })
        )
    }

    /// 仓库切换下拉触发器按钮：显示当前仓库头像 + 名称 + ▾。
    pub(crate) fn render_repo_switcher_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let name = self.display_name();
        // 按钮内名称截断后，悬浮仍可确认仓库完整路径。
        let repo_tooltip = self
            .repo_path
            .as_ref()
            .map(|path| path.display().to_string())
            .or_else(|| self.remote_workspace_label())
            .unwrap_or_else(|| name.clone());
        let enabled = !self.busy;
        let text_color = if enabled {
            ui_theme::CONTENT_PRIMARY
        } else {
            ui_theme::CONTENT_SECONDARY
        };
        BaseButton::new("repo-switcher-trigger")
            .disabled(!enabled)
            .accessibility_label(khaslana::ui_i18n::text(messages::SWITCH_REPOSITORY))
            .focus_visible(|this| this.border_1().border_color(rgb(ui_theme::PRIMARY)))
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(10.0))
            .h(px(ui_theme::CONTROL_HEIGHT_TOOLBAR))
            .px(px(ui_theme::SPACE_3))
            .ml(px(ui_theme::SPACE_4))
            .rounded(px(ui_theme::RADIUS_MD))
            // 画板：仅显示仓库名的白色薄实体（图标 + 名称 + 展开箭头）。
            .bg(rgb(ui_theme::WB_PANEL))
            .shadow(crate::ui::components::control_shadow())
            .when(enabled, |this| this.cursor_pointer())
            .when(!enabled, |this| this.cursor_not_allowed())
            .when(enabled, |this| {
                this.hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                    .active(|this| this.opacity(0.82))
            })
            .when(!enabled, |this| this.opacity(0.5))
            .text_color(rgb(text_color))
            .on_click(cx.listener(|this, _event: &ClickEvent, window, cx| {
                if this.busy {
                    return;
                }
                // 已展开时点击按钮应关闭；close_popups 会清掉菜单，故先记录原状态，
                // 仅在原本未展开时才重新打开，避免“点按钮关不掉”。
                let was_open = this.repo_switcher_menu.is_some();
                this.close_popups();
                if !was_open {
                    this.toggle_repo_switcher(window);
                }
                cx.notify();
            }))
            .child(toolbar_icon(
                ToolbarIcon::Open,
                if enabled {
                    ui_theme::CONTENT_SECONDARY
                } else {
                    ui_theme::CONTENT_TERTIARY
                },
            ))
            .child(
                div()
                    .id("repo-switcher-name")
                    .text_size(px(ui_theme::TYPE_BODY))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .max_w(px(140.0))
                    .min_w(px(0.0))
                    .truncate()
                    .tooltip(move |_window, cx| tooltip_text(repo_tooltip.clone(), cx))
                    .child(name),
            )
            .child(
                div()
                    .text_size(px(10.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child("▾"),
            )
            // paint 时记录按钮的窗口坐标矩形，供下拉菜单锚定与“点击外部关闭”命中判定。
            // 纯记录、不注册鼠标事件，故不拦截按钮自身的点击；不 notify，避免重渲染循环。
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, _window, cx| {
                        entity.update(cx, |this, _cx| {
                            this.repo_switcher_anchor = Some(RepoSwitcherAnchor {
                                x: bounds.origin.x.into(),
                                y: bounds.origin.y.into(),
                                w: bounds.size.width.into(),
                                h: bounds.size.height.into(),
                            });
                        });
                    },
                )
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0)),
            )
    }

    /// 仓库切换下拉 overlay：IDEA 式三区结构（功能 / 打开项目 / 最近项目）。
    /// 组装并按当前搜索词过滤仓库切换下拉的分区数据（渲染与键盘导航共用）。
    fn repo_switcher_filtered_sections(&self) -> RepoSwitcherSections {
        let active_key = self
            .active_tab
            .and_then(|id| self.tab(id))
            .and_then(|tab| tab.path_key());

        let tabs: Vec<RepoSwitcherTabInput> = self
            .tabs
            .iter()
            .filter_map(|tab| {
                let full_path = match tab.location()? {
                    WorkspaceLocation::Local(path) => path.to_string_lossy().into_owned(),
                    WorkspaceLocation::Remote(location) => self.remote_location_label(&location),
                };
                Some(RepoSwitcherTabInput {
                    key: tab.path_key()?,
                    name: tab.display_name(),
                    full_path,
                    last_active: tab.last_active_at,
                    tab_id: tab.id,
                })
            })
            .collect();

        let mut recent: Vec<RepoSwitcherRecentInput> = self
            .repo_switcher_recent
            .iter()
            .map(|(path, ts)| {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.to_string_lossy().to_string());
                RepoSwitcherRecentInput {
                    key: normalize_repo_path(path),
                    name,
                    full_path: path.to_string_lossy().to_string(),
                    last_opened: *ts,
                }
            })
            .collect();

        recent.extend(self.remote_workspaces.recent.iter().map(|(location, ts)| RepoSwitcherRecentInput {
            key: location.key(),
            name: location.name().to_owned(),
            full_path: self.remote_location_label(location),
            last_opened: *ts,
        }));
        recent.sort_by_key(|item| std::cmp::Reverse(item.last_opened));
        let sections = build_repo_switcher_sections(active_key.as_deref(), tabs, recent);
        filter_repo_switcher_sections(sections, self.repo_switcher_search.value.as_str())
    }

    pub(crate) fn render_repo_switcher_menu(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(menu) = self.repo_switcher_menu.as_ref() else {
            return div().into_any_element();
        };
        let menu = menu.clone();

        let query_active = !self.repo_switcher_search.value.trim().is_empty();
        let sections = self.repo_switcher_filtered_sections();

        // 下拉内容区的滚动句柄，内容超出最大高度时滚动并绘制滚动条。
        let viewport: f32 = window.viewport_size().height.into();
        let max_height = (viewport - menu.y - 8.0).clamp(180.0, REPO_SWITCHER_MENU_HEIGHT);
        let switcher_handle = self.scroll_handle("repo-switcher-scroll");
        let switcher_content = div()
            .id("repo-switcher-scroll")
            .flex()
            .flex_col()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&switcher_handle)
            // ── 打开项目区 ──
            .when(!sections.open.is_empty(), |this| {
                this.child(self.repo_switcher_section_header(khaslana::ui_i18n::text(messages::OPEN_PROJECTS)))
                    .children(sections.open.iter().map(|repo| {
                        self.repo_switcher_repo_item(repo.clone(), cx)
                            .into_any_element()
                    }))
            })
            // ── 最近项目区 ──
            .when(!sections.recent.is_empty(), |this| {
                this.child(self.repo_switcher_section_header(khaslana::ui_i18n::text(messages::RECENT_PROJECTS)))
                    .children(sections.recent.iter().map(|repo| {
                        self.repo_switcher_repo_item(repo.clone(), cx)
                            .into_any_element()
                    }))
            })
            // ── 搜索无结果占位 ──
            .when(
                query_active && sections.open.is_empty() && sections.recent.is_empty(),
                |this| {
                    this.child(
                        div()
                            .px_3()
                            .py_4()
                            .text_size(px(12.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(khaslana::ui_i18n::text(messages::NO_MATCHING_REPOSITORIES)),
                    )
                },
            )
            .into_any_element();

        // 搜索和仓库操作固定在顶部，只有仓库列表滚动。
        glass_menu()
            .id("repo-switcher-menu")
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(REPO_SWITCHER_MENU_WIDTH))
            .max_h(px(max_height))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(self.repo_switcher_action_item(
                "repo-switcher-create",
                ToolbarIcon::Plus,
                khaslana::ui_i18n::text(messages::CREATE_REPOSITORY),
                |this, _, _| {
                    this.close_repo_switcher();
                    this.browse_open();
                },
                cx,
            ))
            .child(self.repo_switcher_action_item(
                "repo-switcher-clone",
                ToolbarIcon::Clone,
                khaslana::ui_i18n::text(messages::CLONE_REPOSITORY),
                |this, window, cx| {
                    this.close_repo_switcher();
                    this.open_clone_dialog(window, cx);
                },
                cx,
            ))
            .child(self.repo_switcher_action_item(
                "repo-switcher-open",
                ToolbarIcon::Open,
                khaslana::ui_i18n::text(messages::OPEN_REPOSITORY),
                |this, _, _| {
                    this.close_repo_switcher();
                    this.browse_open();
                },
                cx,
            ))
            .child(self.repo_switcher_action_item(
                "repo-switcher-device",
                ToolbarIcon::Globe,
                ui_text(remote_workspace_resources::CONNECT_DEVICE),
                |this, _, _| {
                    this.close_repo_switcher();
                    let device = this.remote_workspace.as_ref().map(|remote| remote.location.device_id.clone());
                    this.open_device_dialog(device, None);
                },
                cx,
            ))
            .child(
                div()
                    .id("repo-switcher-search-row")
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_1()
                    .p_2()
                    .child(div().flex_1().min_w(px(0.0)).child(self.input(
                        FieldId::RepoSwitcherSearch,
                        false,
                        window,
                        cx,
                    )))
                    .when(query_active, |row| {
                        row.child(
                            icon_button(
                                "repo-switcher-search-clear".into(),
                                ToolbarIcon::Close,
                                khaslana::ui_i18n::text(messages::CLEAR_REPOSITORY_SEARCH),
                                true,
                            )
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.repo_switcher_search.clear();
                                window.focus(&this.repo_switcher_search.focus, cx);
                                cx.notify();
                            })),
                        )
                    }),
            )
            .child(menu_separator())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_h(px(0.0))
                    .max_h(px((max_height - 188.0).max(48.0)))
                    .child(scrollable_frame_when(
                        "repo-switcher-scroll",
                        ScrollbarMode::Vertical,
                        switcher_content,
                        switcher_handle,
                        true,
                        cx,
                    )),
            )
            .into_any_element()
    }

    /// 下拉功能区的一项（新建/克隆/打开/连接设备）。
    fn repo_switcher_action_item(
        &self,
        id: &'static str,
        icon: ToolbarIcon,
        label: &'static str,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        BaseButton::new(id)
            .w_full()
            .justify_start()
            .gap_2()
            .px_3()
            .py_2()
            .text_size(px(12.0))
            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
            .accessibility_label(label)
            .tab_stop(false)
            .focusable(false)
            .cursor_pointer()
            .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
            .on_click(cx.listener(move |this, _event, window, cx| {
                on_click(this, window, cx);
                cx.notify();
            }))
            .child(toolbar_icon(icon, ui_theme::CONTENT_SECONDARY))
            .child(label)
    }

    /// 下拉分区小标题。
    fn repo_switcher_section_header(&self, label: &'static str) -> impl IntoElement {
        div()
            .px_3()
            .pt_2()
            .pb_1()
            .text_size(px(11.0))
            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
            .child(label)
    }

    /// 下拉仓库行：头像 + 名称 + 完整路径；已打开项 hover 显示关闭按钮；
    /// 活动仓库使用选中色优先。
    fn repo_switcher_repo_item(
        &self,
        repo: RepoSwitcherRepo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let path_for_click = repo.full_path.clone();
        let remote = self.remote_workspaces.recent.iter()
            .find(|(location, _)| location.key() == repo.path_key)
            .map(|(location, _)| location.clone());
        let tab_id = repo.tab_id;
        let is_active = repo.active;
        let can_close = repo.tab_id.is_some();
        let close_tab_id = repo.tab_id;

        div()
            .id(format!("repo-switcher-item-{}", repo.path_key))
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .cursor_pointer()
            .when(is_active, |this| this.bg(rgb(ui_theme::STATE_HOVER)))
            .when(!is_active, |this| {
                this.hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
            })
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.close_repo_switcher();
                if let Some(id) = tab_id {
                    this.activate_tab(id);
                } else if let Some(location) = &remote {
                    this.open_remote_location(location.clone());
                } else {
                    this.open_repo(PathBuf::from(&path_for_click), cx);
                }
                cx.notify();
            }))
            .child(repo_avatar(&repo.name))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(1.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .truncate()
                                    .child(repo.name),
                            )
                            .when(is_active, |this| {
                                this.child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(ui_theme::PRIMARY))
                                        .child("✓"),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .truncate()
                            .child(repo.full_path),
                    ),
            )
            .when(can_close, |this| {
                this.child(
                    div()
                        .id(format!("repo-switcher-close-{}", repo.path_key))
                        .flex_none()
                        .size(px(20.0))
                        .items_center()
                        .justify_center()
                        .rounded(px(ui_theme::RADIUS_XS))
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .cursor_pointer()
                        .hover(|this| this.bg(rgb(ui_theme::DESTRUCTIVE)))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            if let Some(id) = close_tab_id {
                                this.close_tab(id);
                            }
                            cx.notify();
                        }))
                        .child("✕"),
                )
            })
    }

    /// 设置中心所有分类共用 Kit Settings 的侧栏、搜索与页面状态。
    pub(crate) fn render_settings_center_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(category) = self.settings_center else {
            return div().into_any_element();
        };

        let settings = self.render_settings_kit(category, window, cx);
        // 面板尺寸按视口钳制：最小窗（860×520，高 DPI 下逻辑视口更小）里
        // 900×640 的固定尺寸会被根圆角裁掉，标题/关闭与底部内容点不到
        // （审查 R3）。AI 页沿用同一尺寸，避免两套壳层。
        let (panel_width, panel_height) = dialog_panel_size(window, 900.0, 640.0);

        // 遮罩不承载关闭：点击遮罩背景、遮罩上方的通知气泡（含其关闭按钮）
        // 都不关闭设置中心——唯一关闭入口是弹窗右上角的「✕」（Ctrl+, 快捷键
        // 保留 toggle 语义）。遮罩自身 occlude() 挡住下层 UI 的点击。
        // 焦点圈挂在遮罩上：Tab/Shift+Tab 在设置中心内循环，不会漏到下层。
        dialog_overlay()
            .id("settings-center-overlay")
            .focus_trap("settings-center-overlay-trap", &self.settings_center_focus)
            .child(
                div()
                    .id("settings-center-panel")
                    .w(panel_width)
                    // 高度按视口钳制；各页面在自己的内容区域滚动。
                    .h(panel_height)
                    .min_w(px(0.0))
                    .rounded(px(ui_theme::RADIUS_PANEL))
                    .bg(rgb(ui_theme::WB_PANEL))
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    // 顶栏：不画底边线，靠留白与侧栏的底色分区。
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .px_4()
                            .py_3()
                            .child(
                                div()
                                    .text_size(px(ui_theme::TYPE_PAGE_TITLE))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .child(khaslana::ui_i18n::text(messages::SETTINGS)),
                            )
                            .child(
                                // 关闭按钮用 Kit 基础按钮：可 Tab 聚焦、
                                // Enter/Space 激活，与其它壳层按钮同一套
                                // 键盘语义（审查 R6）。
                                BaseButton::new("settings-center-close")
                                    .focus_visible(|this| {
                                        this.border_1().border_color(rgb(ui_theme::PRIMARY))
                                    })
                                    .flex_none()
                                    .w(px(28.0))
                                    .h(px(28.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(ui_theme::RADIUS_SM))
                                    .bg(gpui::rgba(0x00000000))
                                    .text_size(px(14.0))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.close_settings_center();
                                        cx.notify();
                                    }))
                                    .child("✕"),
                            ),
                    )
                    // 所有分类由同一个 Kit Settings 管理，AI 只定制组内内容。
                    // 底部内距 12px：滚动视口底缘不贴面板底缘，内容溢出时在
                    // 面板内侧裁切（设计稿 2026-09-23 二次调整）；侧栏底色随之
                    // 停在底缘上方，露出的面板底色即这条内距。
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h(px(0.0))
                            .w_full()
                            .pb(px(12.0))
                            .child(settings),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_tag_context_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(menu) = self.tag_context_menu.clone() else {
            return div().into_any_element();
        };
        let has_remotes = self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.remotes.is_empty());

        glass_menu()
            .id("tag-menu")
            .focus_trap("tag-menu-focus-trap", &self.context_menu_focus)
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(TAG_MENU_WIDTH))
            .child(context_menu_item(
                self,
                "tag-menu",
                "checkout-tag",
                khaslana::ui_i18n::text(messages::CHECK_OUT_TAG),
                !self.busy && !self.merge_in_progress(),
                {
                    let tag = menu.tag.clone();
                    move |this| this.checkout_tag(tag.clone())
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "tag-menu",
                "browse-tag",
                khaslana::ui_i18n::text(messages::BROWSE_THIS_TAG),
                !self.busy,
                {
                    let tag = menu.tag.clone();
                    move |this| this.open_browse_tag(tag.clone())
                },
                cx,
            ))
            .child(context_menu_item_with_context(
                self,
                "tag-menu",
                "copy-name",
                khaslana::ui_i18n::text(messages::COPY_TAG_NAME),
                !self.busy,
                {
                    let tag = menu.tag.clone();
                    move |this, cx| this.copy_tag_name(tag.clone(), cx)
                },
                cx,
            ))
            .child(menu_separator())
            .child(context_menu_item(
                self,
                "tag-menu",
                "push-tag",
                khaslana::ui_i18n::text(messages::PUSH_TO_REMOTE),
                !self.busy && has_remotes,
                {
                    let tag = menu.tag.clone();
                    move |this| this.open_tag_push_dialog(tag.clone())
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "tag-menu",
                "delete-tag",
                khaslana::ui_i18n::text(messages::DELETE_TAG),
                !self.busy,
                {
                    let tag = menu.tag.clone();
                    move |this| this.open_delete_tag_confirm(tag.clone())
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "tag-menu",
                "delete-remote-tag",
                khaslana::ui_i18n::text(messages::DELETE_REMOTE_TAG),
                !self.busy && has_remotes,
                {
                    let tag = menu.tag.clone();
                    let remote = self.current_remote().unwrap_or_default();
                    move |this| this.open_delete_remote_tag_confirm(remote.clone(), tag.clone())
                },
                cx,
            ))
            .into_any_element()
    }

    pub(crate) fn render_stash_context_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(menu) = self.stash_context_menu.clone() else {
            return div().into_any_element();
        };

        glass_menu()
            .id("stash-menu")
            .focus_trap("stash-menu-focus-trap", &self.context_menu_focus)
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(STASH_MENU_WIDTH))
            .child(self.render_stash_context_menu_content(menu.index, cx))
            .into_any_element()
    }

    pub(crate) fn render_workflow_template_context_menu(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(menu) = self.workflow_template_context_menu.clone() else {
            return div().into_any_element();
        };
        let managed = crate::workflow_view::is_managed_workflow_template_path(&menu.path);
        let edit_path = menu.path.clone();
        let copy_path = menu.path.clone();
        let bind_path = menu.path.clone();
        // 删除确认弹窗展示用名称：优先解析出的显示名不可得（坏模板也允许删），退回文件名主干
        let delete_path = menu.path.clone();
        let delete_display_name = menu
            .path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| khaslana::ui_i18n::text(messages::THIS_TEMPLATE).to_string());

        glass_menu()
            .id("workflow-template-menu")
            .focus_trap(
                "workflow-template-menu-focus-trap",
                &self.context_menu_focus,
            )
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(WORKFLOW_TEMPLATE_MENU_WIDTH))
            .when(!managed, |this| this.child(context_menu_item_with_context(
                self,
                "workflow-template-menu",
                "edit-template",
                khaslana::ui_i18n::text(messages::EDIT_THIS_TEMPLATE),
                !self.busy,
                move |this, cx| {
                    this.workflow_template_context_menu = None;
                    let path = edit_path.clone();
                    this.open_workflow_editor_for_path(path, false, cx);
                },
                cx,
            )))
            .child(context_menu_item_with_context(
                self,
                "workflow-template-menu",
                "duplicate-template",
                khaslana::ui_i18n::text(messages::DUPLICATE),
                !self.busy,
                move |this, cx| {
                    this.workflow_template_context_menu = None;
                    let path = copy_path.clone();
                    this.open_workflow_editor_for_path(path, true, cx);
                },
                cx,
            ))
            .child(context_menu_item_with_context(
                self,
                "workflow-template-menu",
                "bind-shortcut",
                khaslana::ui_i18n::text(messages::BIND_SHORTCUT),
                !self.busy,
                move |this, _cx| {
                    this.workflow_template_context_menu = None;
                    let path = bind_path.clone();
                    this.open_workflow_shortcut_binding_dialog(path);
                },
                cx,
            ))
            .when(!managed, |this| this.child(menu_separator()))
            .when(!managed, |this| this.child(context_menu_item_with_context(
                self,
                "workflow-template-menu",
                "delete-template",
                khaslana::ui_i18n::text(messages::DELETE_TEMPLATE),
                !self.busy,
                move |this, _cx| {
                    this.workflow_template_context_menu = None;
                    let path = delete_path.clone();
                    let name = delete_display_name.clone();
                    this.open_delete_workflow_template_confirm(path, name);
                },
                cx,
            )))
            .into_any_element()
    }

    /// 打开「删除工作流模板」确认弹窗。
    pub(crate) fn open_delete_workflow_template_confirm(
        &mut self,
        path: PathBuf,
        display_name: String,
    ) {
        self.active_dialog =
            Some(DialogState::ConfirmDeleteWorkflowTemplate { path, display_name });
        self.last_error = None;
    }

    /// 删除工作流模板文件（纯本地 IO，小文件同步执行）；若它是当前加载的
    /// 工作流则同时清空详情区，避免残留失效引用。
    pub(crate) fn delete_workflow_template(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if crate::workflow_view::is_managed_workflow_template_path(&path) {
            self.notify_error(khaslana::ui_i18n::text(messages::REMOTE_TEMPLATES_CANNOT_BE_DELETED_DIRECTLY_MANAGE_LOCAL_COPIES_IN), cx);
            return;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                let file_name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                if self.workflow_state.selected_template_path.as_ref() == Some(&path) {
                    self.clear_workflow_file();
                    self.workflow_state.selected_template_path = None;
                }
                // 模板删除后同步移除其快捷键绑定，键位当场释放。
                self.remove_workflow_shortcut_binding(&file_name, cx);
                self.refresh_workflow_templates();
                self.status = khaslana::ui_i18n::encode(messages::WORKFLOW_TEMPLATE_DELETED, &[("file_name", &(file_name).to_string())]);
                self.notify_success(khaslana::ui_i18n::format(messages::WORKFLOW_TEMPLATE_DELETED, &[("file_name", &(file_name).to_string())]), cx);
            }
            Err(err) => {
                self.last_error = Some(khaslana::ui_i18n::encode(messages::COULD_NOT_DELETE_WORKFLOW_TEMPLATE, &[("err", &(err).to_string())]));
            }
        }
    }

    /// 按模板文件名移除工作流快捷键绑定（大小写不敏感匹配键）；存在且有
    /// 变化时保存并重注册。删除模板与设置页「清除」共用。
    pub(crate) fn remove_workflow_shortcut_binding(&mut self, file: &str, cx: &mut Context<Self>) {
        let stale_key = self
            .workflow_shortcut_bindings
            .bindings
            .keys()
            .find(|key| key.eq_ignore_ascii_case(file))
            .cloned();
        if let Some(key) = stale_key {
            self.workflow_shortcut_bindings.bindings.remove(&key);
            self.persist_workflow_shortcut_bindings(cx);
        }
    }

    /// 模板改名保存后把快捷键绑定迁移到新文件名（键位 + 后台标志保留）。
    /// 「复制为副本」不走这里（副本是新文件、无绑定可迁）；目标名已有
    /// 陈旧孤儿绑定时直接覆盖。
    pub(crate) fn migrate_workflow_shortcut_binding(
        &mut self,
        old_file: &str,
        new_file: &str,
        cx: &mut Context<Self>,
    ) {
        if new_file.is_empty() || old_file.eq_ignore_ascii_case(new_file) {
            return;
        }
        let old_key = self
            .workflow_shortcut_bindings
            .bindings
            .keys()
            .find(|key| key.eq_ignore_ascii_case(old_file))
            .cloned();
        if let Some(old_key) = old_key {
            let binding = self
                .workflow_shortcut_bindings
                .bindings
                .remove(&old_key)
                .expect("binding key was just found");
            self.workflow_shortcut_bindings
                .bindings
                .insert(new_file.to_string(), binding);
            self.persist_workflow_shortcut_bindings(cx);
        }
    }

    pub(crate) fn render_change_context_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(menu) = self.change_context_menu.clone() else {
            return div().into_any_element();
        };
        let selected_count = self.change_selection.selected(&menu.scope).len();
        let selected_paths = self.selected_change_paths(menu.scope.clone());
        let all_paths = self.change_paths(menu.scope.clone());
        let all_count = all_paths.len();
        let can_stage = !self.busy && self.workspace_ready() && self.remote_workspace_write_blocker().is_none();
        let can_discard = !self.is_remote_workspace() && !self.busy && !self.merge_in_progress();

        let mut menu_el = glass_menu()
            .id("change-menu")
            .focus_trap("change-menu-focus-trap", &self.context_menu_focus)
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(CHANGE_MENU_WIDTH))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.credential_context_menu.is_some() {
                        this.credential_context_menu = None;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            });

        menu_el = match menu.scope {
            DiffScope::Staged => menu_el
                .child(context_menu_item_with_context(
                    self,
                    "change-menu",
                    "copy-absolute-path",
                    khaslana::ui_i18n::text(messages::COPY_ABSOLUTE_PATH),
                    true,
                    {
                        let path = menu.path.clone();
                        move |this, cx| this.copy_file_absolute_path(path.clone(), cx)
                    },
                    cx,
                ))
                .child(context_menu_item_with_context(
                    self,
                    "change-menu",
                    "open-parent-directory",
                    khaslana::ui_i18n::text(messages::OPEN_CONTAINING_FOLDER),
                    !self.is_remote_workspace(),
                    {
                        let path = menu.path.clone();
                        move |this, cx| this.open_file_parent_directory(path.clone(), cx)
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "view-file-history",
                    khaslana::ui_i18n::text(messages::VIEW_FILE_HISTORY),
                    true,
                    {
                        let path = menu.path.clone();
                        move |this| this.view_file_history(path.clone())
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "blame-file",
                    khaslana::ui_i18n::text(messages::VIEW_FILE_ATTRIBUTION),
                    !self.is_remote_workspace(),
                    {
                        let path = menu.path.clone();
                        move |this| this.open_blame_file(path.clone())
                    },
                    cx,
                ))
                .child(menu_separator())
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "unstage-selected",
                    khaslana::ui_i18n::text(messages::UNSTAGE_SELECTED_FILES),
                    selected_count > 0 && can_stage,
                    |this| this.unstage_selected(),
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "unstage-all",
                    khaslana::ui_i18n::text(messages::UNSTAGE_ALL_FILES),
                    all_count > 0 && can_stage,
                    |this| this.unstage_all(),
                    cx,
                ))
                .child(menu_separator())
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "discard-single",
                    khaslana::ui_i18n::text(messages::DISCARD_CHANGES),
                    can_discard,
                    {
                        let path = menu.path.clone();
                        let scope = menu.scope.clone();
                        move |this| {
                            this.open_discard_change_confirm_dialog(
                                vec![path.clone()],
                                scope.clone(),
                                DiscardTarget::Single,
                            )
                        }
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "discard-selected",
                    khaslana::ui_i18n::text(messages::DISCARD_SELECTED_CHANGES),
                    selected_count > 0 && can_discard,
                    {
                        let paths = selected_paths.clone();
                        let scope = menu.scope.clone();
                        move |this| {
                            this.open_discard_change_confirm_dialog(
                                paths.clone(),
                                scope.clone(),
                                DiscardTarget::Selected,
                            )
                        }
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "discard-all",
                    khaslana::ui_i18n::text(messages::DISCARD_ALL_CHANGES),
                    all_count > 0 && can_discard,
                    {
                        let paths = all_paths.clone();
                        let scope = menu.scope.clone();
                        move |this| {
                            this.open_discard_change_confirm_dialog(
                                paths.clone(),
                                scope.clone(),
                                DiscardTarget::All,
                            )
                        }
                    },
                    cx,
                )),
            DiffScope::Unstaged => menu_el
                .child(context_menu_item_with_context(
                    self,
                    "change-menu",
                    "copy-absolute-path",
                    khaslana::ui_i18n::text(messages::COPY_ABSOLUTE_PATH),
                    true,
                    {
                        let path = menu.path.clone();
                        move |this, cx| this.copy_file_absolute_path(path.clone(), cx)
                    },
                    cx,
                ))
                .child(context_menu_item_with_context(
                    self,
                    "change-menu",
                    "open-parent-directory",
                    khaslana::ui_i18n::text(messages::OPEN_CONTAINING_FOLDER),
                    !self.is_remote_workspace(),
                    {
                        let path = menu.path.clone();
                        move |this, cx| this.open_file_parent_directory(path.clone(), cx)
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "view-file-history",
                    khaslana::ui_i18n::text(messages::VIEW_FILE_HISTORY),
                    true,
                    {
                        let path = menu.path.clone();
                        move |this| this.view_file_history(path.clone())
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "blame-file",
                    khaslana::ui_i18n::text(messages::VIEW_FILE_ATTRIBUTION),
                    !self.is_remote_workspace(),
                    {
                        let path = menu.path.clone();
                        move |this| this.open_blame_file(path.clone())
                    },
                    cx,
                ))
                .child(menu_separator())
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "stage-selected",
                    khaslana::ui_i18n::text(messages::STAGE_SELECTED_FILES),
                    selected_count > 0 && can_stage,
                    |this| this.stage_selected(),
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "stage-all",
                    khaslana::ui_i18n::text(messages::STAGE_ALL_FILES),
                    all_count > 0 && can_stage,
                    |this| this.stage_all(),
                    cx,
                ))
                .child(menu_separator())
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "discard-single",
                    khaslana::ui_i18n::text(messages::DISCARD_CHANGES),
                    can_discard,
                    {
                        let path = menu.path.clone();
                        let scope = menu.scope.clone();
                        move |this| {
                            this.open_discard_change_confirm_dialog(
                                vec![path.clone()],
                                scope.clone(),
                                DiscardTarget::Single,
                            )
                        }
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "discard-selected",
                    khaslana::ui_i18n::text(messages::DISCARD_SELECTED_CHANGES),
                    selected_count > 0 && can_discard,
                    {
                        let paths = selected_paths;
                        let scope = menu.scope.clone();
                        move |this| {
                            this.open_discard_change_confirm_dialog(
                                paths.clone(),
                                scope.clone(),
                                DiscardTarget::Selected,
                            )
                        }
                    },
                    cx,
                ))
                .child(context_menu_item(
                    self,
                    "change-menu",
                    "discard-all",
                    khaslana::ui_i18n::text(messages::DISCARD_ALL_CHANGES),
                    all_count > 0 && can_discard,
                    {
                        let paths = all_paths;
                        let scope = menu.scope.clone();
                        move |this| {
                            this.open_discard_change_confirm_dialog(
                                paths.clone(),
                                scope.clone(),
                                DiscardTarget::All,
                            )
                        }
                    },
                    cx,
                )),
        };

        menu_el.into_any_element()
    }

    pub(crate) fn render_file_path_context_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(menu) = self.file_path_context_menu.clone() else {
            return div().into_any_element();
        };

        glass_menu()
            .id("file-path-menu")
            .focus_trap("file-path-menu-focus-trap", &self.context_menu_focus)
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(FILE_PATH_MENU_WIDTH))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(context_menu_item_with_context(
                self,
                "file-path-menu",
                "copy-absolute-path",
                khaslana::ui_i18n::text(messages::COPY_ABSOLUTE_PATH),
                true,
                {
                    let path = menu.path.clone();
                    move |this, cx| this.copy_file_absolute_path(path.clone(), cx)
                },
                cx,
            ))
            .child(context_menu_item_with_context(
                self,
                "file-path-menu",
                "open-parent-directory",
                khaslana::ui_i18n::text(messages::OPEN_CONTAINING_FOLDER),
                !self.is_remote_workspace(),
                {
                    let path = menu.path.clone();
                    move |this, cx| this.open_file_parent_directory(path.clone(), cx)
                },
                cx,
            ))
            // 「追溯此文件」对 HEAD 版本追溯（v1 不支持对任意提交 blame）
            .child(context_menu_item(
                self,
                "file-path-menu",
                "view-file-history",
                khaslana::ui_i18n::text(messages::VIEW_FILE_HISTORY),
                true,
                {
                    let path = menu.path.clone();
                    move |this| this.view_file_history(path.clone())
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "file-path-menu",
                "blame-file",
                khaslana::ui_i18n::text(messages::VIEW_FILE_ATTRIBUTION),
                !self.is_remote_workspace(),
                {
                    let path = menu.path.clone();
                    move |this| this.open_blame_file(path.clone())
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "file-path-menu",
                "explain-in-wiki",
                khaslana::ui_i18n::text(messages::EXPLAIN_IN_WIKI),
                !self.is_remote_workspace(),
                {
                    let path = menu.path.clone();
                    move |this| this.open_wiki_from_file(path.clone(), None)
                },
                cx,
            ))
            .into_any_element()
    }

    pub(crate) fn render_commit_context_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(menu) = self.commit_context_menu.clone() else {
            return div().into_any_element();
        };
        let is_merge_commit = menu.parent_count > 1;
        let revert_label = if is_merge_commit {
            khaslana::ui_i18n::text(messages::REVERT_MERGE_COMMIT)
        } else {
            khaslana::ui_i18n::text(messages::REVERT_COMMIT)
        };
        let can_change_repository = !self.is_remote_workspace() && !self.busy && !self.merge_in_progress();

        glass_menu()
            .id("commit-menu")
            .focus_trap("commit-menu-focus-trap", &self.context_menu_focus)
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(COMMIT_MENU_WIDTH))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.credential_context_menu.is_some() {
                        this.credential_context_menu = None;
                        cx.notify();
                    }
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::format(messages::COMMIT, &[("arg0", &(menu.short_oid).to_string())])),
            )
            .child(menu_separator())
            .when(menu.is_unpushed, |this| {
                let can_uncommit = can_change_repository && menu.is_head;
                let label = if menu.is_head {
                    khaslana::ui_i18n::text(messages::RESTORE_TO_STAGING_AREA)
                } else {
                    khaslana::ui_i18n::text(messages::RESTORE_TO_STAGING_AREA_LATEST_COMMIT_ONLY)
                };
                this.child(context_menu_item(
                    self,
                    "commit-menu",
                    "uncommit-to-staged",
                    label,
                    can_uncommit,
                    {
                        let oid = menu.oid.clone();
                        let summary = menu.summary.clone();
                        move |this| {
                            this.open_uncommit_to_staged_confirm_dialog(
                                oid.clone(),
                                summary.clone(),
                            )
                        }
                    },
                    cx,
                ))
                .child(menu_separator())
            })
            .child(context_menu_item(
                self,
                "commit-menu",
                "reset-soft",
                khaslana::ui_i18n::text(messages::SOFT_RESET_BRANCH_TO_THIS_COMMIT),
                can_change_repository,
                {
                    let oid = menu.oid.clone();
                    let summary = menu.summary.clone();
                    move |this| {
                        this.open_reset_confirm_dialog(
                            oid.clone(),
                            summary.clone(),
                            ResetMode::Soft,
                        )
                    }
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "commit-menu",
                "reset-mixed",
                khaslana::ui_i18n::text(messages::MIXED_RESET_BRANCH_TO_THIS_COMMIT),
                can_change_repository,
                {
                    let oid = menu.oid.clone();
                    let summary = menu.summary.clone();
                    move |this| {
                        this.open_reset_confirm_dialog(
                            oid.clone(),
                            summary.clone(),
                            ResetMode::Mixed,
                        )
                    }
                },
                cx,
            ))
            .child(context_menu_item(
                self,
                "commit-menu",
                "reset-hard",
                khaslana::ui_i18n::text(messages::HARD_RESET_BRANCH_TO_THIS_COMMIT),
                can_change_repository,
                {
                    let oid = menu.oid.clone();
                    let summary = menu.summary.clone();
                    move |this| {
                        this.open_reset_confirm_dialog(
                            oid.clone(),
                            summary.clone(),
                            ResetMode::Hard,
                        )
                    }
                },
                cx,
            ))
            .child(menu_separator())
            .child(context_menu_item(
                self,
                "commit-menu",
                "revert",
                revert_label,
                can_change_repository,
                {
                    let oid = menu.oid.clone();
                    let summary = menu.summary.clone();
                    move |this| {
                        if is_merge_commit {
                            this.open_revert_merge_confirm_dialog(oid.clone(), summary.clone())
                        } else {
                            this.open_revert_confirm_dialog(oid.clone(), summary.clone())
                        }
                    }
                },
                cx,
            ))
            // 拣选提交：合并提交暂不支持（需要 -m mainline 语义，后续迭代）。
            .child(context_menu_item(
                self,
                "commit-menu",
                "cherry-pick",
                if is_merge_commit {
                    khaslana::ui_i18n::text(messages::CHERRY_PICK_COMMIT_MERGE_COMMITS_ARE_NOT_SUPPORTED)
                } else {
                    khaslana::ui_i18n::text(messages::CHERRY_PICK_COMMIT_ONTO_CURRENT_BRANCH)
                },
                can_change_repository && !is_merge_commit,
                {
                    let oid = menu.oid.clone();
                    move |this| this.cherry_pick_commit(oid.clone())
                },
                cx,
            ))
            .child(menu_separator())
            .child(context_menu_item(
                self,
                "commit-menu",
                "create-tag",
                khaslana::ui_i18n::text(messages::CREATE_TAG_AT_THIS_COMMIT),
                can_change_repository,
                {
                    let oid = menu.oid.clone();
                    let summary = menu.summary.clone();
                    move |this| this.open_tag_form_dialog(Some(oid.clone()), summary.clone())
                },
                cx,
            ))
            .child(self.commit_copy_sha_menu_item(menu.oid.clone(), cx))
            .into_any_element()
    }

    pub(crate) fn render_credential_context_menu(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(menu) = self.credential_context_menu.clone() else {
            return div().into_any_element();
        };
        let Some(record) = self
            .credential_records
            .iter()
            .find(|record| record.id == menu.record_id)
            .cloned()
        else {
            return div().into_any_element();
        };

        let name = Some(credential_record_label(&record));
        let target = Some(credential_display_target(&record));
        let username = Some(record.username.clone());
        let key_path = record.key_path.clone();

        glass_menu()
            .id("credential-menu")
            .focus_trap("credential-menu-focus-trap", &self.context_menu_focus)
            .absolute()
            .left(px(menu.x))
            .top(px(menu.y))
            .w(px(CREDENTIAL_MENU_WIDTH))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(self.credential_copy_menu_item(
                "credential-menu",
                "copy-name",
                khaslana::ui_i18n::text(messages::COPY_NAME),
                name,
                khaslana::ui_i18n::text(messages::CREDENTIAL_NAME),
                cx,
            ))
            .child(self.credential_copy_menu_item(
                "credential-menu",
                "copy-target",
                khaslana::ui_i18n::text(messages::COPY_HOST_REMOTE),
                target,
                khaslana::ui_i18n::text(messages::HOST_REMOTE),
                cx,
            ))
            .child(self.credential_copy_menu_item(
                "credential-menu",
                "copy-username",
                khaslana::ui_i18n::text(messages::COPY_USERNAME),
                username,
                khaslana::ui_i18n::text(messages::USERNAME),
                cx,
            ))
            .child(self.credential_copy_menu_item(
                "credential-menu",
                "copy-key-path",
                khaslana::ui_i18n::text(messages::COPY_SSH_KEY_PATH),
                key_path,
                khaslana::ui_i18n::text(messages::SSH_KEY_PATH),
                cx,
            ))
            .into_any_element()
    }

    /// 凭据菜单的复制条目：与通用 `context_menu_item` 同一套键盘模型
    /// （登记动作 + 选中高亮），仅复制目标与成功提示不同。
    fn credential_copy_menu_item(
        &self,
        menu_id: &str,
        id: &str,
        label: &'static str,
        text: Option<String>,
        status_label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let enabled = text
            .as_ref()
            .is_some_and(|text| !text.is_empty() && text != "-");
        let on_click = {
            let text = text.clone();
            Rc::new(
                move |this: &mut RepositoryView, cx: &mut Context<RepositoryView>| {
                    this.copy_credential_text(text.clone(), status_label, cx);
                },
            ) as Rc<dyn Fn(&mut RepositoryView, &mut Context<RepositoryView>)>
        };
        let selected = self.register_context_menu_action(menu_id, id, enabled, on_click);
        context_menu_row(id, label, enabled, selected).on_click(cx.listener(
            move |this, _event, _window, cx| {
                cx.stop_propagation();
                if enabled {
                    this.copy_credential_text(text.clone(), status_label, cx);
                    cx.notify();
                }
            },
        ))
    }

    /// 提交菜单的「复制 SHA」条目：同通用键盘模型（登记 + 选中高亮）。
    fn commit_copy_sha_menu_item(&self, oid: String, cx: &mut Context<Self>) -> impl IntoElement {
        let on_click = {
            let oid = oid.clone();
            Rc::new(
                move |this: &mut RepositoryView, cx: &mut Context<RepositoryView>| {
                    this.copy_commit_sha(oid.clone(), cx);
                },
            ) as Rc<dyn Fn(&mut RepositoryView, &mut Context<RepositoryView>)>
        };
        let selected = self.register_context_menu_action("commit-menu", "copy-sha", true, on_click);
        context_menu_row("copy-sha", khaslana::ui_i18n::text(messages::COPY_SHA_TO_CLIPBOARD), true, selected)
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.copy_commit_sha(oid.clone(), cx);
                cx.notify();
            }))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
    }

    pub(crate) fn render_column_splitter(
        &self,
        target: ResizeTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let entity = cx.entity();
        let active = self.resize_state(target).is_some();
        let horizontal = matches!(
            target,
            ResizeTarget::HistoryDetails | ResizeTarget::HistoryInspectorHeight
        );
        // 弹窗或弹层菜单打开期间分割线不响应：不显示拖拽光标、不高亮、不响应鼠标，
        // 避免弹层边缘容差区内的悬停/点击被分割线抢走。
        let interactive = column_splitter_accepts_mouse_events(
            self.background_pointer_blocked(),
            self.any_popup_menu_open(),
        );
        // 侧栏和变更列表的拖拽区只保留透明命中范围，悬停和拖动均不画线。
        // 其他分栏仍保留既有指示；侧栏间隙为 16px，页面内部面板间隙为 8px。
        let gap = if target == ResizeTarget::Sidebar {
            crate::chrome_view::SHELL_PADDING
        } else if target == ResizeTarget::HistoryInspectorHeight {
            12.0
        } else {
            ui_theme::SPACE_2
        };
        let indicator_color = if active {
            rgb(ui_theme::PRIMARY)
        } else {
            rgb(ui_theme::BORDER_STRONG)
        };

        div()
            .id(format!("column-splitter-{target:?}"))
            .group("column-splitter")
            .flex_none()
            .relative()
            .items_center()
            .justify_center()
            .map(|this| {
                if horizontal {
                    this.h(px(gap)).w_full()
                } else {
                    this.w(px(gap)).h_full()
                }
            })
            .when(interactive, |this| {
                this.cursor(if horizontal {
                    CursorStyle::ResizeRow
                } else {
                    CursorStyle::ResizeColumn
                })
            })
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _event: &MouseUpEvent, _window, cx| {
                    if this.resize_state(target).is_some() {
                        this.finish_resize_column(target);
                        cx.notify();
                    }
                }),
            )
            .child(if matches!(target, ResizeTarget::Sidebar | ResizeTarget::Changes) {
                div().into_any_element()
            } else if horizontal {
                if target == ResizeTarget::HistoryInspectorHeight {
                    div()
                        .absolute()
                        .left(px(0.0))
                        .right(px(0.0))
                        .top(px(4.0))
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .w(px(48.0))
                                .h(px(4.0))
                                .rounded_full()
                                .bg(indicator_color),
                        )
                        .into_any_element()
                } else {
                    div()
                        .absolute()
                        .left(px(0.0))
                        .right(px(0.0))
                        .top(px(3.0))
                        .h(px(2.0))
                        .rounded_full()
                        .when(!active, |this| this.opacity(0.0))
                        .when(interactive && !active, |this| {
                            this.group_hover("column-splitter", |this| this.opacity(1.0))
                        })
                        .bg(indicator_color)
                        .into_any_element()
                }
            } else {
                div()
                    .absolute()
                    .left(px((gap - 2.0) / 2.0))
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .w(px(2.0))
                    .rounded_full()
                    .when(!active, |this| this.opacity(0.0))
                    .when(interactive && !active, |this| {
                        this.group_hover("column-splitter", |this| this.opacity(1.0))
                    })
                    .bg(indicator_color)
                    .into_any_element()
            })
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                    move |bounds, hitbox, window, _| {
                        window.on_mouse_event({
                            let entity = entity.clone();
                            move |event: &MouseDownEvent, phase, window, cx| {
                                // Capture 按后向前派发，不能在那里绕过遮罩命中检查。
                                if !crate::ui_helpers::pointer_drag_can_start(
                                    phase, hitbox.is_hovered(window), event.button,
                                ) || !bounds.contains(&event.position) {
                                    return;
                                }
                                entity.update(cx, |this, cx| {
                                    if !column_splitter_accepts_mouse_events(
                                        this.background_pointer_blocked(),
                                        this.any_popup_menu_open(),
                                    ) {
                                        this.finish_resize_column(target);
                                        cx.notify();
                                        return;
                                    }
                                    if event.click_count >= 2 {
                                        this.reset_resize_target(target);
                                    } else {
                                        this.start_resize_column(target, event);
                                    }
                                    cx.notify();
                                });
                            }
                        });
                        window.on_mouse_event({
                            let entity = entity.clone();
                            move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase != gpui::DispatchPhase::Capture { return; }
                                let (resizing, active_dialog, popup_open) = {
                                    let view = entity.read(cx);
                                    (
                                        view.resize_state(target).is_some(),
                                        view.background_pointer_blocked(),
                                        view.any_popup_menu_open(),
                                    )
                                };
                                if column_splitter_should_clear_resize(
                                    active_dialog || popup_open || !event.dragging(),
                                    resizing,
                                ) {
                                    entity.update(cx, |this, cx| {
                                        this.finish_resize_column(target);
                                        cx.notify();
                                    });
                                    return;
                                }
                                if !resizing
                                    || !event.dragging()
                                    || !column_splitter_accepts_mouse_events(
                                        active_dialog,
                                        popup_open,
                                    )
                                {
                                    return;
                                }
                                entity.update(cx, |this, cx| {
                                    this.update_resize_column(target, event);
                                    cx.notify();
                                });
                            }
                        });
                        window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                            let (resizing, active_dialog, popup_open) = {
                                let view = entity.read(cx);
                                (
                                    view.resize_state(target).is_some(),
                                    view.background_pointer_blocked(),
                                    view.any_popup_menu_open(),
                                )
                            };
                            if !resizing {
                                return;
                            }
                            if !column_splitter_accepts_mouse_events(active_dialog, popup_open)
                                && !column_splitter_should_clear_resize(
                                    active_dialog || popup_open,
                                    resizing,
                                )
                            {
                                return;
                            }
                            entity.update(cx, |this, cx| {
                                this.finish_resize_column(target);
                                cx.notify();
                            });
                        });
                    },
                )
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0)),
            )
    }

    pub(crate) fn render_status(&self) -> impl IntoElement {
        let status_label = if self.busy {
            ui_text(messages::RUNNING)
        } else if self.remote_workspace_offline() {
            ui_text(remote_workspace_resources::OFFLINE)
        } else if self.is_remote_workspace() {
            ui_text(remote_workspace_resources::REMOTE)
        } else {
            ui_text(messages::READY)
        };
        let branch = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.head.as_deref())
            .unwrap_or(khaslana::ui_i18n::text(messages::NO_REPOSITORY_OPEN));
        let staged_count = self.change_indexes.staged.len();
        let unstaged_count = self.change_indexes.unstaged.len();
        // 状态栏用 Kit StatusBar 的三区结构（left 固定左、center 伸缩、right 固定右）。
        // Kit 默认带底色与顶边线，这里覆盖掉：状态栏坐在外壳的环境底上，
        // 自己铺色会糊掉窗口底部两角，面板投影已经足够分层。
        // 单行状态文字使用 11px 辅助信息尺寸，显式行高保证文字完整显示。
        StatusBar::new()
            .h(px(chrome_view::STATUS_BAR_HEIGHT))
            .py(px(0.0))
            .px(px(ui_theme::SPACE_4))
            .bg(ui_theme::rgba(0x00000000))
            .border_color(ui_theme::rgba(0x00000000))
            .text_size(px(ui_theme::TYPE_META))
            .line_height(px(18.0))
            .left(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_none()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(rgb(if self.busy {
                                ui_theme::PRIMARY
                            } else {
                                ui_theme::GIT_ADDED
                            })),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(status_label),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(branch.to_string()),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(if self.busy {
                        rgb(ui_theme::PRIMARY)
                    } else {
                        rgb(ui_theme::CONTENT_SECONDARY)
                    })
                    .id("status-message")
                    .when_some(self.remote_workspace_label(), |status, target| {
                        status.tooltip(move |_, cx| tooltip_text(target.clone(), cx))
                    })
                    .child(if self.busy {
                        format!("{}...", khaslana::ui_i18n::resolve(&self.status))
                    } else if let Some(label) = self.remote_workspace_label() {
                        khaslana::ui_i18n::resolve(&khaslana::ui_i18n::encode_with_messages(
                            crate::remote_workspace_resources::STATUS,
                            &[("target", &label)],
                            &[("status", &self.status)],
                        ))
                    } else {
                        khaslana::ui_i18n::resolve(&self.status)
                    }),
            )
            .when_some(self.last_error.clone(), |this, error| {
                this.child(
                    div()
                        .max_w(px(360.0))
                        .truncate()
                        .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
                        .child(khaslana::ui_i18n::format(messages::ERROR, &[("error", &khaslana::ui_i18n::resolve(&error))])),
                )
            })
            .right(
                div()
                    .flex_none()
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::format(messages::UNSTAGED_STAGED, &[("unstaged_count", &(unstaged_count).to_string()), ("staged_count", &(staged_count).to_string())])),
            )
            .right(
                div()
                    .flex_none()
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
            )
    }

    pub(crate) fn has_active_loading(&self) -> bool {
        let tab = self.active_tab_state();
        tab.operation_kind.shows_progress()
            && (tab.busy || tab.loading != RepositoryLoading::default())
    }

    pub(crate) fn render_feedback_layer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // 所有通知气泡统一在右下角堆叠（按队列顺序），不再按重要度分左右；
        // 每个气泡（成功/信息/警告/错误）都带关闭按钮（feedback_bubble 内置）。
        let mut stack = feedback_stack();
        for feedback in self.feedbacks.iter() {
            stack = stack.child(feedback_bubble(feedback, cx));
        }

        div()
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .child(stack)
            // 状态文字已在底栏展示，操作期间只保留轻量进度线，避免重复悬浮框。
            .when(self.has_active_loading(), |this| {
                this.child(bottom_progress_bar(self.progress_phase))
            })
    }

    pub(crate) fn render_credentials(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(pending) = self.pending_credential.as_ref() else {
            return div().into_any_element();
        };

        // 焦点圈：凭据回调期间焦点移入提示面板，Tab 在面板内循环，
        // 不会漏到被它遮住的下层交互。
        div()
            .id("credential-prompt")
            .focus_trap("credential-prompt-trap", &self.credential_prompt_focus)
            .absolute()
            .top(px(70.0))
            .right(px(18.0))
            .w(px(420.0))
            .p_3()
            .rounded_sm()
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_PANEL))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_2()
            .cursor(CursorStyle::Arrow)
            .occlude()
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::text(messages::CREDENTIALS_REQUIRED)),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::format(messages::REMOTE, &[("arg0", &(pending.request.url).to_string())])),
            )
            .child(self.input(FieldId::CredentialUsername, true, window, cx))
            .when(
                self.credential_form_mode == CredentialFormMode::Https,
                |this| this.child(self.input(FieldId::CredentialSecret, true, window, cx)),
            )
            .when(
                self.credential_form_mode == CredentialFormMode::Ssh,
                |this| {
                    this.child(self.toggle_row(
                        "credential-use-ssh-agent",
                        khaslana::ui_i18n::text(messages::USE_SSH_AGENT),
                        self.credential_use_ssh_agent,
                        |this, _, _| this.credential_use_ssh_agent = !this.credential_use_ssh_agent,
                        cx,
                    ))
                    .when(!self.credential_use_ssh_agent, |this| {
                        this.child(self.input(FieldId::CredentialKeyPath, true, window, cx))
                    })
                    .child(self.input(
                        FieldId::CredentialPassphrase,
                        true,
                        window,
                        cx,
                    ))
                },
            )
            .child(self.toggle_row(
                "save-credential",
                khaslana::ui_i18n::text(messages::SAVE_TO_SYSTEM_CREDENTIAL_MANAGER),
                self.save_credential,
                |this, _, _| this.save_credential = !this.save_credential,
                cx,
            ))
            .when(self.save_credential, |this| {
                this.child(self.input(FieldId::CredentialDisplayName, true, window, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(!self.save_credential, |this| this.opacity(0.55))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(khaslana::ui_i18n::text(messages::REUSE_SCOPE)),
                    )
                    .child(self.credential_scope_button(
                        khaslana::ui_i18n::text(messages::THIS_REMOTE_ONLY),
                        CredentialScope::RemoteUrl,
                        self.save_credential,
                        cx,
                    ))
                    .child(self.credential_scope_button(
                        khaslana::ui_i18n::text(messages::SAME_HOST),
                        CredentialScope::Host,
                        self.save_credential,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .justify_end()
                    .child(self.primary_button(
                        khaslana::ui_i18n::text(messages::USE_CREDENTIALS),
                        true,
                        |this, _, _| this.use_credentials(),
                        cx,
                    ))
                    .child(self.button(
                        khaslana::ui_i18n::text(messages::CANCEL),
                        true,
                        |this, _, _| this.cancel_credential_request(),
                        cx,
                    )),
            )
            .into_any_element()
    }
}

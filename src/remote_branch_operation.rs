#[path = "ui_resources/remote_branch_operation_messages.rs"]
mod messages;

use crate::ui::theme::rgb;
use gpui::{
    Animation, AnimationExt, Context, IntoElement, MouseButton, Window, div, prelude::*, px,
};
use khaslana::{BranchInfo, BranchKind, RepositorySnapshot, ui_i18n::UiMessage};

use crate::{
    FieldId, RepositoryView, ScrollbarMode, remote_workspace_resources as remote_messages,
    scrollable_frame_intrinsic,
    ui::{
        components::dialog_actions,
        icons::{ToolbarIcon, toolbar_icon_rotated},
        theme as ui_theme,
    },
};

const REMOTE_OPERATION_DIALOG_WIDTH: f32 = 640.0;
const REMOTE_OPERATION_CONTROL_HEIGHT: f32 = 34.0;
const REMOTE_OPERATION_BRANCH_MENU_HEIGHT: f32 = 240.0;
/// 菜单展开动画时长，与 `ui_theme::MOTION_FAST_MS` 同一档（120ms）。
const MENU_OPEN_ANIMATION: std::time::Duration = std::time::Duration::from_millis(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RemoteBranchOperationKind {
    Pull,
    Push,
    SetUpstream,
}

impl RemoteBranchOperationKind {
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Pull => khaslana::ui_i18n::text(messages::PULL),
            Self::Push => khaslana::ui_i18n::text(messages::PUSH),
            Self::SetUpstream => khaslana::ui_i18n::text(messages::SET_UPSTREAM),
        }
    }

    pub(crate) fn confirm_label(self) -> &'static str {
        match self {
            Self::Pull => khaslana::ui_i18n::text(messages::PULL),
            Self::Push => khaslana::ui_i18n::text(messages::PUSH),
            Self::SetUpstream => khaslana::ui_i18n::text(messages::SETTINGS),
        }
    }

    fn help(self, remote_workspace: bool) -> &'static str {
        match self {
            Self::Pull if remote_workspace => khaslana::ui_i18n::text(remote_messages::FF_ONLY),
            Self::Pull => {
                khaslana::ui_i18n::text(messages::PULL_FETCHES_THE_SELECTED_REMOTE_THEN_MERGES_THE_REMOTE_BRANCH)
            }
            Self::Push => {
                khaslana::ui_i18n::text(messages::PUSH_SENDS_THE_CURRENT_LOCAL_BRANCH_TO_THE_SPECIFIED_REMOTE)
            }
            Self::SetUpstream => {
                khaslana::ui_i18n::text(messages::UPSTREAM_IS_USED_TO_CALCULATE_PULL_AND_PUSH_STATUS_RELATIVE)
            }
        }
    }

    pub(crate) fn requires_existing_remote_branch(self) -> bool {
        matches!(self, Self::Pull | Self::SetUpstream)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct RemoteBranchOperationState {
    pub(crate) local_branch: Option<String>,
    pub(crate) selected_remote: Option<String>,
    pub(crate) refreshing: bool,
    pub(crate) branch_dropdown_open: bool,
    /// 远端下拉菜单展开态（与 branch_dropdown_open 互不影响）。
    pub(crate) remote_dropdown_open: bool,
    /// 拉取时是否用变基代替合并。
    pub(crate) use_rebase: bool,
}

impl RemoteBranchOperationState {
    pub(crate) fn clear(&mut self) {
        self.local_branch = None;
        self.selected_remote = None;
        self.refreshing = false;
        self.branch_dropdown_open = false;
        self.remote_dropdown_open = false;
        self.use_rebase = false;
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RemoteBranchDialogDefaults {
    pub(crate) local_branch: String,
    pub(crate) remote: String,
    pub(crate) remote_branch: String,
}

pub(crate) fn current_local_branch(snapshot: &RepositorySnapshot) -> Option<&BranchInfo> {
    snapshot
        .branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.is_head)
}

pub(crate) fn local_branch_by_name<'a>(
    snapshot: &'a RepositorySnapshot,
    name: &str,
) -> Option<&'a BranchInfo> {
    snapshot
        .branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.name == name)
}

pub(crate) fn default_remote_branch_for(
    local_branch: &BranchInfo,
    selected_remote: &str,
) -> String {
    local_branch
        .upstream
        .as_deref()
        .and_then(|upstream| strip_remote_prefix(upstream, selected_remote))
        .map(str::to_string)
        .unwrap_or_else(|| local_branch.name.clone())
}

pub(crate) fn remote_branch_names<'a>(
    snapshot: &'a RepositorySnapshot,
    remote: &str,
) -> Vec<&'a str> {
    let mut names = snapshot
        .branches
        .iter()
        .filter(|branch| branch.kind == BranchKind::Remote)
        .filter_map(|branch| strip_remote_prefix(&branch.name, remote))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names
}

pub(crate) fn remote_branch_exists(
    snapshot: &RepositorySnapshot,
    remote: &str,
    remote_branch: &str,
) -> bool {
    remote_branch_names(snapshot, remote)
        .into_iter()
        .any(|branch| branch == remote_branch)
}

pub(crate) fn remote_branch_dialog_defaults(
    snapshot: &RepositorySnapshot,
    current_remote: Option<String>,
) -> Result<RemoteBranchDialogDefaults, String> {
    let local_branch = current_local_branch(snapshot)
        .ok_or_else(|| khaslana::ui_i18n::encode(messages::NOT_ON_A_LOCAL_BRANCH_CANNOT_PULL_OR_PUSH, &[]))?;
    let remote = current_remote
        .filter(|remote| snapshot.remotes.iter().any(|info| info.name == *remote))
        .or_else(|| {
            snapshot
                .remotes
                .iter()
                .find(|remote| remote.name == "origin")
                .map(|remote| remote.name.clone())
        })
        .or_else(|| snapshot.remotes.first().map(|remote| remote.name.clone()))
        .ok_or_else(|| khaslana::ui_i18n::encode(messages::THIS_REPOSITORY_HAS_NO_REMOTE, &[]))?;
    let remote_branch = default_remote_branch_for(local_branch, &remote);
    Ok(RemoteBranchDialogDefaults {
        local_branch: local_branch.name.clone(),
        remote,
        remote_branch,
    })
}

fn strip_remote_prefix<'a>(name: &'a str, remote: &str) -> Option<&'a str> {
    name.strip_prefix(remote)
        .and_then(|rest| rest.strip_prefix('/'))
        .filter(|rest| !rest.is_empty())
}

/// 远端 / 远程分支共用的下拉菜单行：`TYPE_BODY`(12px) 正文、选中底 + 右侧勾、
/// hover、单行截断。统一字号的关键——Kit PopupMenu 行硬编码 14px 且无公开 API
/// 可改，故两个下拉都走这套自绘行。
fn operation_dropdown_row(
    label: String,
    selected: bool,
    on_select: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_sm()
        .cursor_pointer()
        .text_size(px(ui_theme::TYPE_BODY))
        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
        .when(selected, |this| this.bg(rgb(ui_theme::PRIMARY_SUBTLE)))
        .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            on_select(window, cx);
        })
        .child(div().min_w(px(0.0)).truncate().child(label))
        .when(selected, |this| {
            this.child(
                div()
                    .flex_none()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::PRIMARY))
                    .child("\u{2713}"),
            )
        })
}

/// 远端 / 远程分支共用的下拉面板：撑满触发器宽度（left_0/right_0）、
/// SURFACE_RAISED 表面 + 圆角边框阴影、外部点击关闭、120ms 展开动画。
/// `header` 可选（远程分支放搜索框，远端不放）。宽度撑满是与 Kit 内容自适应
/// 菜单的另一处关键差异。
fn operation_dropdown_panel(
    scroll_id: &'static str,
    animation_id: &'static str,
    header: Option<gpui::AnyElement>,
    content: gpui::AnyElement,
    content_present: bool,
    handle: gpui::ScrollHandle,
    on_outside: impl Fn(&mut gpui::App) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .absolute()
        .top(px(REMOTE_OPERATION_CONTROL_HEIGHT + 6.0))
        .left_0()
        .right_0()
        .rounded_md()
        .border_1()
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .bg(rgb(ui_theme::SURFACE_RAISED))
        .shadow_md()
        .occlude()
        .on_mouse_down_out(move |_event, _window, cx| on_outside(cx))
        .when_some(header, |this, header| {
            this.child(
                div()
                    .px_2()
                    .py_2()
                    .border_b_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .child(header),
            )
        })
        .child(
            div()
                .max_h(px(REMOTE_OPERATION_BRANCH_MENU_HEIGHT))
                .when(content_present, |this| {
                    this.h(px(REMOTE_OPERATION_BRANCH_MENU_HEIGHT))
                })
                .when(!content_present, |this| this.flex_none())
                .child(scrollable_frame_intrinsic(
                    scroll_id,
                    ScrollbarMode::Vertical,
                    content,
                    handle,
                    cx,
                )),
        )
        .with_animation(
            animation_id,
            // gpui-pre 的 `easing` 模块私有，内联同一条 quint ease-out 曲线。
            Animation::new(MENU_OPEN_ANIMATION).with_easing(|delta: f32| {
                let delta = delta.clamp(0.0, 1.0);
                1.0 - (1.0 - delta).powi(5)
            }),
            |this, value| this.opacity(value).mt(px(6.0 - 6.0 * value)),
        )
}

/// 设备上的拉取和切换分支都会改写工作树，要求连未跟踪文件也已处理。
fn clean_worktree_blocker(snapshot: &RepositorySnapshot) -> Option<UiMessage> {
    (!snapshot.changes.is_empty()).then_some(remote_messages::DIRTY)
}

impl RepositoryView {
    pub(crate) fn remote_checkout_blocker(&self) -> Option<UiMessage> {
        if !self.is_remote_workspace() {
            return None;
        }
        self.remote_workspace_write_blocker()
            .or_else(|| self.snapshot.as_ref().and_then(clean_worktree_blocker))
    }

    pub(crate) fn remote_sync_blocker(
        &self,
        kind: RemoteBranchOperationKind,
    ) -> Option<UiMessage> {
        if !self.is_remote_workspace() {
            return None;
        }
        if self.remote_workspace_offline() {
            return Some(remote_messages::OFFLINE);
        }
        if !self.workspace_ready() {
            return Some(remote_messages::CONNECTING);
        }
        let blocker = match kind {
            RemoteBranchOperationKind::Pull => self.remote_checkout_blocker(),
            RemoteBranchOperationKind::Push => self.remote_workspace_write_blocker(),
            RemoteBranchOperationKind::SetUpstream => Some(remote_messages::UNSUPPORTED),
        };
        blocker.or_else(|| {
            self.snapshot.as_ref().and_then(current_local_branch).is_none()
                .then_some(messages::NOT_ON_A_LOCAL_BRANCH_CANNOT_PULL_OR_PUSH)
        })
    }

    pub(crate) fn remote_sync_dialog_blocker(&self, kind: RemoteBranchOperationKind) -> Option<UiMessage> {
        self.remote_sync_blocker(kind).or_else(|| {
            // 弹窗内的获取操作也会更新工作树快照。设备若已切换分支，不能把原先
            // 选择的上游套到新的 HEAD 上，即便原来的本地分支仍然存在。
            let current = self.snapshot.as_ref().and_then(current_local_branch)?;
            (self.is_remote_workspace()
                && self.remote_branch_operation.local_branch.as_deref() != Some(current.name.as_str()))
                .then_some(remote_messages::BRANCH_CHANGED)
        })
    }

    pub(crate) fn render_remote_branch_operation_dialog(
        &self,
        kind: RemoteBranchOperationKind,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let remote_workspace = self.is_remote_workspace();
        // 操作弹窗打开后也可能断线，旧快照不能继续提交操作或刷新远端。
        if let Some(reason) = self.remote_sync_dialog_blocker(kind) {
            return self.dialog_panel(kind.title(), cx)
                .w(px(REMOTE_OPERATION_DIALOG_WIDTH))
                .child(self.render_remote_workspace_label("remote-branch-location", Some(480.0)))
                .child(khaslana::ui_i18n::text(reason))
                .child(dialog_actions().child(self.button(
                    khaslana::ui_i18n::text(messages::CANCEL),
                    true,
                    |this, _, _| this.close_dialog(),
                    cx,
                )));
        }
        let snapshot = self.snapshot.as_ref();
        let mut remotes = snapshot
            .map(|snapshot| snapshot.remotes.clone())
            .unwrap_or_default();
        if remote_workspace && kind == RemoteBranchOperationKind::Push {
            for remote in &mut remotes {
                if let Some(url) = self.remote_push_url(&remote.name) {
                    remote.url = url.to_owned();
                }
            }
        }
        let local_branch = snapshot
            .and_then(|snapshot| {
                self.remote_branch_operation
                    .local_branch
                    .as_deref()
                    .and_then(|name| local_branch_by_name(snapshot, name))
                    .or_else(|| current_local_branch(snapshot))
            })
            .map(|branch| branch.name.clone());
        let local_branch_label = local_branch.as_deref().unwrap_or(khaslana::ui_i18n::text(messages::NO_LOCAL_BRANCH)).to_string();
        let selected_remote = self
            .remote_branch_operation
            .selected_remote
            .clone()
            .or_else(|| self.current_remote())
            .unwrap_or_default();
        let remote_branch = self.remote_branch_name.value.trim().to_string();
        let branch_exists = snapshot.is_some_and(|snapshot| {
            remote_branch_exists(snapshot, &selected_remote, &remote_branch)
        });
        let remote_exists = remotes.iter().any(|remote| remote.name == selected_remote);
        let can_confirm = !self.busy
            && !self.remote_branch_operation.refreshing
            && remote_exists
            && local_branch.is_some()
            && !remote_branch.is_empty()
            && (!kind.requires_existing_remote_branch() || branch_exists);
        let missing_branch_hint = if kind.requires_existing_remote_branch()
            && !remote_branch.is_empty()
            && !branch_exists
        {
            Some(khaslana::ui_i18n::text(messages::REMOTE_BRANCH_DOES_NOT_EXIST_REFRESH_OR_CHOOSE_AN_EXISTING))
        } else {
            None
        };

        self.dialog_panel(kind.title(), cx)
            .w(px(REMOTE_OPERATION_DIALOG_WIDTH))
            .when(remote_workspace, |this| {
                this.child(self.render_remote_workspace_label("remote-branch-location", Some(480.0)))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .child(khaslana::ui_i18n::text(messages::CURRENT_LOCAL_BRANCH)),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .truncate()
                                    .child(local_branch_label),
                            ),
                    )
                    .child(self.button(
                        khaslana::ui_i18n::text(messages::REFRESH),
                        !self.busy && !selected_remote.is_empty(),
                        |this, _, _| this.refresh_remote_branch_operation(),
                        cx,
                    )),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(kind.help(remote_workspace)),
            )
            .child(self.remote_selector(remotes, selected_remote.clone(), cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(khaslana::ui_i18n::text(messages::REMOTE_BRANCH)),
                    )
                    .child(self.remote_branch_editable_selector(
                        selected_remote.clone(),
                        window,
                        cx,
                    ))
                    .when_some(missing_branch_hint, |this, hint| {
                        this.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(rgb(ui_theme::DESTRUCTIVE))
                                .child(hint),
                        )
                    }),
            )
            // 拉取时显示"用变基代替合并"勾选框
            .when(!remote_workspace && kind == RemoteBranchOperationKind::Pull, |this| {
                let checked = self.remote_branch_operation.use_rebase;
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(self.toggle_switch(
                            "pull-use-rebase-toggle",
                            checked,
                            false,
                            |this, _next, _, _| {
                                this.remote_branch_operation.use_rebase =
                                    !this.remote_branch_operation.use_rebase;
                            },
                            cx,
                        ))
                        .child(
                            div()
                                .id("pull-use-rebase-label")
                                .cursor_pointer()
                                .text_size(px(12.0))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.remote_branch_operation.use_rebase =
                                        !this.remote_branch_operation.use_rebase;
                                    cx.notify();
                                }))
                                .child(khaslana::ui_i18n::text(messages::REBASE_INSTEAD_OF_MERGING)),
                        ),
                )
            })
            .child(
                dialog_actions()
                    .child(self.button(khaslana::ui_i18n::text(messages::CANCEL), !self.busy, |this, _, _| this.close_dialog(), cx))
                    .child(self.primary_button(
                        kind.confirm_label(),
                        can_confirm,
                        move |this, _, _| this.confirm_remote_branch_operation(kind),
                        cx,
                    )),
            )
    }

    /// 远端选择：Kit DropdownMenu 提供方向键、Esc、外部关闭、滚动与焦点恢复。
    /// 远端选择：与远程分支同款自绘下拉（12px 行 + 撑满宽度），不再用 Kit
    /// PopupMenu（其行字号 14px 硬编码、菜单宽度内容自适应，与远程分支不一致）。
    fn remote_selector(
        &self,
        remotes: Vec<khaslana::RemoteInfo>,
        selected_remote: String,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected_url = remotes
            .iter()
            .find(|remote| remote.name == selected_remote)
            .map(|remote| remote.url.clone());
        let disabled = remotes.is_empty() || self.busy;
        let trigger_label = if selected_remote.is_empty() {
            khaslana::ui_i18n::text(messages::SELECT_REMOTE).to_string()
        } else {
            selected_remote.clone()
        };
        let open = self.remote_branch_operation.remote_dropdown_open && !disabled;
        let entity = cx.entity();
        let close_entity = entity.clone();
        let handle = self.scroll_handle("remote-branch-operation-remote-list");
        let content_present = !remotes.is_empty();
        let selected_for_rows = selected_remote.clone();

        let content = div()
            .id("remote-branch-operation-remote-list")
            .flex()
            .flex_col()
            .max_h(px(REMOTE_OPERATION_BRANCH_MENU_HEIGHT))
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&handle)
            .py_1()
            .when(!content_present, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(ui_theme::TYPE_BODY))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::THIS_REPOSITORY_HAS_NO_REMOTE)),
                )
            })
            .children(
                remotes
                    .into_iter()
                    .map(move |remote| {
                        let name = remote.name.clone();
                        let selected = name == selected_for_rows;
                        let entity = entity.clone();
                        operation_dropdown_row(name.clone(), selected, move |_window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.select_remote_branch_operation_remote(name.clone());
                                cx.notify();
                            });
                        })
                    })
                    .collect::<Vec<_>>(),
            )
            .into_any_element();

        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::REMOTES)),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .child(
                        div()
                            .id("remote-branch-operation-remote-select")
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .w_full()
                            .h(px(REMOTE_OPERATION_CONTROL_HEIGHT))
                            .px_3()
                            .rounded(px(ui_theme::RADIUS_SM))
                            .border_1()
                            .border_color(rgb(ui_theme::BORDER_MUTED))
                            .bg(rgb(ui_theme::INPUT_BG))
                            .text_size(px(ui_theme::TYPE_BODY))
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .when(disabled, |this| this.opacity(0.55).cursor_not_allowed())
                            .when(!disabled, |this| {
                                this.cursor_pointer()
                                    .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _event, _window, cx| {
                                    if disabled {
                                        return;
                                    }
                                    this.remote_branch_operation.remote_dropdown_open =
                                        !this.remote_branch_operation.remote_dropdown_open;
                                    cx.stop_propagation();
                                    cx.notify();
                                }),
                            )
                            .child(div().min_w(px(0.0)).truncate().child(trigger_label))
                            .child(toolbar_icon_rotated(
                                ToolbarIcon::ChevronRight,
                                ui_theme::CONTENT_SECONDARY,
                                90.0,
                            )),
                    )
                    .when(open, |this| {
                        let menu = operation_dropdown_panel(
                            "remote-branch-operation-remote-list",
                            "remote-branch-operation-remote-menu",
                            None,
                            content,
                            content_present,
                            handle,
                            move |cx| {
                                let _ = close_entity.update(cx, |this, cx| {
                                    this.remote_branch_operation.remote_dropdown_open = false;
                                    cx.notify();
                                });
                            },
                            cx,
                        );
                        this.child(gpui::deferred(menu).with_priority(100))
                    }),
            )
            .when_some(selected_url, |this, url| {
                let label = div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .truncate();
                if self.is_remote_workspace() {
                    this.child(label.id("device-remote-url")
                        .child(url.replace('\n', " · "))
                        .tooltip(move |_, cx| crate::ui::components::tooltip_text(url.clone(), cx)))
                } else {
                    this.child(label.child(url))
                }
            })
    }

    fn remote_branch_editable_selector(
        &self,
        selected_remote: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let branches = self
            .snapshot
            .as_ref()
            .map(|snapshot| {
                remote_branch_names(snapshot, &selected_remote)
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let dropdown_open = self.remote_branch_operation.branch_dropdown_open;
        let disabled = self.busy || self.remote_branch_operation.refreshing;

        div()
            .relative()
            .w_full()
            .child(self.input(FieldId::RemoteBranchName, false, window, cx))
            .child(
                div()
                    .absolute()
                    .right(px(1.0))
                    .top(px(1.0))
                    .bottom(px(1.0))
                    .w(px(34.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_l_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::INPUT_BG))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .when(!disabled, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                    })
                    .when(disabled, |this| this.opacity(0.55).cursor_not_allowed())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event, window, cx| {
                            if disabled {
                                return;
                            }
                            let next_open = !this.remote_branch_operation.branch_dropdown_open;
                            this.remote_branch_operation.branch_dropdown_open = next_open;
                            this.remote_branch_search.clear();
                            if next_open {
                                window.focus(&this.remote_branch_search.focus, cx);
                            } else {
                                window.focus(&this.remote_branch_name.focus, cx);
                            }
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    )
                    .child(toolbar_icon_rotated(
                        ToolbarIcon::ChevronRight,
                        ui_theme::CONTENT_SECONDARY,
                        90.0,
                    )),
            )
            .when(dropdown_open, |this| {
                let menu = self.remote_branch_dropdown_menu(selected_remote, branches, window, cx);
                this.child(gpui::deferred(menu).with_priority(100))
            })
    }

    fn remote_branch_dropdown_menu(
        &self,
        selected_remote: String,
        branches: Vec<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected_branch = self.remote_branch_name.value.trim().to_string();
        let search = self.remote_branch_search.value.trim().to_lowercase();
        let current_remote = selected_remote.clone();
        let branches = branches
            .into_iter()
            .filter(|branch| {
                if search.is_empty() {
                    true
                } else {
                    let full_name = format!("{selected_remote}/{branch}").to_lowercase();
                    branch.to_lowercase().contains(&search) || full_name.contains(&search)
                }
            })
            .collect::<Vec<_>>();
        let content_present = !branches.is_empty();
        let handle = self.scroll_handle("remote-branch-operation-branch-list");
        let entity = cx.entity();
        let close_entity = entity.clone();

        let content = div()
            .id("remote-branch-operation-branch-list")
            .flex()
            .flex_col()
            .max_h(px(REMOTE_OPERATION_BRANCH_MENU_HEIGHT))
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&handle)
            .py_1()
            .when(!content_present, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::NO_REMOTE_BRANCHES_REFRESH_TO_FETCH_THEM)),
                )
            })
            .children(
                branches
                    .into_iter()
                    .map(move |branch| {
                        let value = branch.clone();
                        let label = format!("{current_remote}/{branch}");
                        let selected = selected_branch == branch;
                        let entity = entity.clone();

                        operation_dropdown_row(label, selected, move |window, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                this.remote_branch_name.set_value(value.clone());
                                this.remote_branch_operation.branch_dropdown_open = false;
                                window.focus(&this.remote_branch_name.focus, cx);
                                cx.stop_propagation();
                                cx.notify();
                            });
                        })
                    })
                    .collect::<Vec<_>>(),
            )
            .into_any_element();

        operation_dropdown_panel(
            "remote-branch-operation-branch-list",
            "remote-branch-operation-branch-menu",
            Some(self.input(FieldId::RemoteBranchSearch, false, window, cx)),
            content,
            content_present,
            handle,
            move |cx| {
                let _ = close_entity.update(cx, |this, cx| {
                    this.remote_branch_operation.branch_dropdown_open = false;
                    this.remote_branch_search.clear();
                    cx.notify();
                });
            },
            cx,
        )
    }
}

#[cfg(test)]
#[path = "tests/remote_branch_operation.rs"]
mod tests;

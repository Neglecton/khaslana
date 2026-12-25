#[path = "ui_resources/submodule_view_messages.rs"]
mod messages;

use std::collections::BTreeMap;

use gpui::{Context, CursorStyle, IntoElement, MouseButton, div, prelude::*, px};
use khaslana::{SubmoduleInfo, SubmoduleRemoteSyncStatus, SubmoduleState};

use crate::ui::theme::rgb;
use crate::{
    DialogState, RepositoryView, ScrollbarMode, UiEvent, placeholder_row, scrollable_frame_when,
    send_ui_event, tasks::TaskKind, ui::theme as ui_theme,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SubmoduleDialogState {
    pub(crate) items: Vec<SubmoduleInfo>,
    pub(crate) remote_statuses: BTreeMap<String, SubmoduleRemoteSyncStatus>,
    pub(crate) loading: bool,
    pub(crate) remote_loading: bool,
    pub(crate) loaded: bool,
    pub(crate) request_id: u64,
    pub(crate) remote_request_id: u64,
    pub(crate) error: Option<String>,
    pub(crate) remote_error: Option<String>,
}

impl SubmoduleDialogState {
    pub(crate) fn invalidate(&mut self) {
        self.items.clear();
        self.remote_statuses.clear();
        self.loading = false;
        self.remote_loading = false;
        self.loaded = false;
        self.request_id = self.request_id.wrapping_add(1).max(1);
        self.remote_request_id = self.remote_request_id.wrapping_add(1).max(1);
        self.error = None;
        self.remote_error = None;
    }
}

pub(crate) fn submodule_request_matches(
    state: &SubmoduleDialogState,
    repository_load_id: u64,
    load_id: u64,
    request_id: u64,
) -> bool {
    load_id == repository_load_id && request_id == state.request_id
}

pub(crate) fn submodule_remote_request_matches(
    state: &SubmoduleDialogState,
    repository_load_id: u64,
    load_id: u64,
    request_id: u64,
) -> bool {
    load_id == repository_load_id && request_id == state.remote_request_id
}

pub(crate) fn operation_refreshes_submodule_dialog(message: &str) -> bool {
    let Some(key) = khaslana::ui_i18n::message_key(message) else { return false; };
    key == crate::operation_ui_resources::SUBMODULE_SYNCED.key
        || key == crate::operation_ui_resources::SUBMODULES_UPDATED.key
        || key == crate::operation_ui_resources::SUBMODULE_UPDATED.key
}

impl RepositoryView {
    pub(crate) fn open_submodule_manager(&mut self) {
        if self.repo_path.is_none() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        }
        self.close_popups();
        self.active_dialog = Some(DialogState::SubmoduleManager);
        self.status = khaslana::ui_i18n::encode(messages::SUBMODULE_OPENED, &[]);
        self.last_error = None;
        if !self.submodule_dialog.loaded && !self.submodule_dialog.loading {
            self.load_submodules();
        }
    }

    pub(crate) fn load_submodules(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        };
        let service = self.service_for_tab(tab_id);
        let tx = self.tx.clone();
        let load_id = self.repository_load_id;
        let request_id = {
            let state = &mut self.submodule_dialog;
            state.request_id = state.request_id.wrapping_add(1).max(1);
            state.remote_request_id = state.remote_request_id.wrapping_add(1).max(1);
            state.loading = true;
            state.remote_loading = false;
            state.remote_statuses.clear();
            state.error = None;
            state.remote_error = None;
            state.request_id
        };
        self.status = khaslana::ui_i18n::encode(messages::LOADING_SUBMODULE_LIST, &[]);

        self.tasks.spawn(TaskKind::Short, move || {
            let result = (|| -> khaslana::Result<Vec<SubmoduleInfo>> {
                let repo = khaslana::GitService::open_repository(repo_path)?;
                service.submodules(&repo)
            })();
            match result {
                Ok(items) => send_ui_event(
                    &tx,
                    UiEvent::SubmodulesLoaded {
                        tab_id,
                        items,
                        load_id,
                        request_id,
                    },
                ),
                Err(err) => send_ui_event(
                    &tx,
                    UiEvent::SubmodulesLoadFailed {
                        tab_id,
                        error: err.to_string(),
                        load_id,
                        request_id,
                    },
                ),
            }
        });
    }

    pub(crate) fn load_submodule_remote_statuses(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        if !self.submodule_dialog.loaded || self.submodule_dialog.items.is_empty() {
            return;
        }

        let service = self.service_for_tab(tab_id);
        let tx = self.tx.clone();
        let load_id = self.repository_load_id;
        let request_id = {
            let state = &mut self.submodule_dialog;
            state.remote_request_id = state.remote_request_id.wrapping_add(1).max(1);
            state.remote_loading = true;
            state.remote_error = None;
            state.remote_statuses = state
                .items
                .iter()
                .map(|module| (module.name.clone(), SubmoduleRemoteSyncStatus::Checking))
                .collect();
            state.remote_request_id
        };
        self.status = khaslana::ui_i18n::encode(messages::CHECKING_SUBMODULE_REMOTE_STATUS, &[]);

        self.tasks.spawn(TaskKind::Long, move || {
            let result = (|| -> khaslana::Result<Vec<(String, SubmoduleRemoteSyncStatus)>> {
                let repo = khaslana::GitService::open_repository(repo_path)?;
                service.submodule_remote_sync_statuses(&repo)
            })();
            match result {
                Ok(statuses) => send_ui_event(
                    &tx,
                    UiEvent::SubmoduleRemoteStatusesLoaded {
                        tab_id,
                        statuses,
                        load_id,
                        request_id,
                    },
                ),
                Err(err) => send_ui_event(
                    &tx,
                    UiEvent::SubmoduleRemoteStatusesLoadFailed {
                        tab_id,
                        error: err.to_string(),
                        load_id,
                        request_id,
                    },
                ),
            }
        });
    }

    pub(crate) fn update_submodules(&mut self) {
        if !self.ensure_no_merge_in_progress(khaslana::ui_i18n::text(messages::SYNC_RECORDED_SUBMODULE_REVISIONS)) {
            return;
        }
        if self.repo_path.is_none() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        }
        self.with_repo_keep_dialog_blocking(
            crate::operation_ui_resources::SUBMODULE_SYNCED,
            move |service, repo| service.update_submodules(repo),
        );
    }

    pub(crate) fn update_submodules_to_remote_latest(&mut self) {
        if !self.ensure_no_merge_in_progress(khaslana::ui_i18n::text(messages::UPDATE_SUBMODULES)) {
            return;
        }
        if self.repo_path.is_none() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        }
        self.with_repo_keep_dialog_blocking(
            crate::operation_ui_resources::SUBMODULES_UPDATED,
            move |service, repo| service.update_submodules_to_remote_latest(repo),
        );
    }

    pub(crate) fn update_submodule_to_remote_latest(&mut self, name: String) {
        if !self.ensure_no_merge_in_progress(khaslana::ui_i18n::text(messages::UPDATE_SUBMODULES)) {
            return;
        }
        if self.repo_path.is_none() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::OPEN_A_REPOSITORY_FIRST, &[]));
            return;
        }
        let label = khaslana::ui_i18n::LocalizedMessage::new(crate::operation_ui_resources::SUBMODULE_UPDATED, &[("name", &name)]);
        self.with_repo_keep_dialog_owned_blocking(label, move |service, repo| {
            service.update_submodule_to_remote_latest(repo, &name)
        });
    }

    pub(crate) fn render_submodule_manager_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let state = &self.submodule_dialog;
        let rows = if state.loading && !state.loaded {
            vec![placeholder_row(khaslana::ui_i18n::text(messages::LOADING_SUBMODULE_LIST_2)).into_any_element()]
        } else if let Some(error) = state.error.as_ref() {
            vec![self.submodule_dialog_placeholder(khaslana::ui_i18n::format(messages::FAILED_TO_LOAD_SUBMODULE_LIST_ERROR, &[("error", &(error).to_string())]))]
        } else if state.loaded && state.items.is_empty() {
            vec![placeholder_row(khaslana::ui_i18n::text(messages::THIS_REPOSITORY_HAS_NO_SUBMODULES)).into_any_element()]
        } else {
            state
                .items
                .iter()
                .map(|module| self.submodule_dialog_row(module, cx).into_any_element())
                .collect::<Vec<_>>()
        };
        let can_update = state.loaded
            && !state.items.is_empty()
            && !self.busy
            && !state.loading
            && !self.merge_in_progress();

        div()
            .id("dialog-子模块")
            .w(px(940.0))
            .max_h(px(640.0))
            .p_4()
            .rounded_sm()
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .shadow_lg()
            .flex()
            .flex_col()
            .gap_3()
            .cursor(CursorStyle::Arrow)
            .occlude()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .child(
                        div()
                            .text_size(px(ui_theme::TYPE_TITLE))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(khaslana::ui_i18n::text(messages::SUBMODULES)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.button(
                                khaslana::ui_i18n::text(messages::REFRESH),
                                !self.busy && !state.loading,
                                |this, _, _| this.load_submodules(),
                                cx,
                            ))
                            .child(self.button(
                                khaslana::ui_i18n::text(messages::SYNC_RECORDED_REVISIONS),
                                can_update,
                                |this, _, _| this.update_submodules(),
                                cx,
                            ))
                            .child(self.primary_button(
                                khaslana::ui_i18n::text(messages::UPDATE_TO_REMOTE_LATEST),
                                can_update,
                                |this, _, _| this.update_submodules_to_remote_latest(),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(if state.remote_loading {
                        khaslana::ui_i18n::text(messages::THE_LIST_IS_READ_ONLY_WHEN_OPENING_THIS_DIALOG_AHEAD)
                    } else {
                        khaslana::ui_i18n::text(messages::THE_LIST_IS_READ_ONLY_WHEN_OPENING_THIS_DIALOG_SYNC)
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_h(px(0.0))
                    .max_h(px(430.0))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .rounded_sm()
                    .child(self.submodule_dialog_header())
                    .child({
                        let handle = self.scroll_handle("submodule-manager-list");
                        let content = div()
                            .id("submodule-manager-list")
                            .flex()
                            .flex_col()
                            .flex_1()
                            .gap_0()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .overflow_y_scroll()
                            .track_scroll(&handle)
                            .children(rows)
                            .into_any_element();
                        scrollable_frame_when(
                            "submodule-manager-list",
                            ScrollbarMode::Vertical,
                            content,
                            handle,
                            !state.items.is_empty(),
                            cx,
                        )
                    }),
            )
            .child(div().flex().justify_end().child(self.button(
                khaslana::ui_i18n::text(messages::CLOSE),
                !self.busy,
                |this, _, _| this.close_dialog(),
                cx,
            )))
    }

    fn submodule_dialog_placeholder(&self, text: String) -> gpui::AnyElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .px_3()
            .py_4()
            .text_size(px(ui_theme::TYPE_BODY))
            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
            .child(text)
            .into_any_element()
    }

    fn submodule_dialog_header(&self) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .text_size(px(ui_theme::TYPE_META))
            .font_weight(gpui::FontWeight::BOLD)
            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .justify_center()
                    .child(khaslana::ui_i18n::text(messages::PATH)),
            )
            .child(div().flex_none().flex().justify_center().child(khaslana::ui_i18n::text(messages::STATUS)))
            .child(
                div()
                    .flex_none()
                    .w(px(86.0))
                    .flex()
                    .justify_center()
                    .child(khaslana::ui_i18n::text(messages::TARGET)),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(86.0))
                    .flex()
                    .justify_center()
                    .child(khaslana::ui_i18n::text(messages::CURRENT)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .justify_center()
                    .child("URL"),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(92.0))
                    .flex()
                    .justify_center()
                    .child(khaslana::ui_i18n::text(messages::ACTIONS)),
            )
    }

    fn submodule_dialog_row(
        &self,
        module: &SubmoduleInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let target = module.index_id.as_deref().map(short_oid).unwrap_or("-");
        let current = module.workdir_id.as_deref().map(short_oid).unwrap_or("-");
        let url = module.url.as_deref().unwrap_or(khaslana::ui_i18n::text(messages::URL_NOT_CONFIGURED));
        let module_name = module.name.clone();
        let remote_status = self.submodule_dialog.remote_statuses.get(&module.name);
        let (status_label, status_tone) = submodule_status_display(module, remote_status);
        div()
            .id(format!("submodule-manager-row-{}", module.path.display()))
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_2()
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .text_size(px(ui_theme::TYPE_BODY))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .truncate()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(module.path.display().to_string()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(ui_theme::TYPE_META))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(module.name.clone()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .child(submodule_status_pill(status_label, status_tone)),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(86.0))
                    .truncate()
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(target.to_string()),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(86.0))
                    .truncate()
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(current.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(url.to_string()),
            )
            .child(div().flex_none().w(px(92.0)).child(self.button(
                khaslana::ui_i18n::text(messages::UPDATE_LATEST),
                !self.busy && !self.merge_in_progress(),
                move |this, _, _| this.update_submodule_to_remote_latest(module_name.clone()),
                cx,
            )))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubmoduleStatusTone {
    Ready,
    Info,
    Warning,
    Danger,
    Muted,
}

pub(crate) fn submodule_status_display(
    module: &SubmoduleInfo,
    remote_status: Option<&SubmoduleRemoteSyncStatus>,
) -> (String, SubmoduleStatusTone) {
    if let Some(label) = submodule_local_issue_label(&module.status) {
        return (label.to_string(), SubmoduleStatusTone::Warning);
    }

    match remote_status {
        Some(SubmoduleRemoteSyncStatus::UpToDate) => {
            (khaslana::ui_i18n::text(messages::UP_TO_DATE_WITH_REMOTE).to_string(), SubmoduleStatusTone::Ready)
        }
        Some(SubmoduleRemoteSyncStatus::Behind(behind)) => {
            (khaslana::ui_i18n::format(messages::BEHIND_BEHIND, &[("behind", &(behind).to_string())]), SubmoduleStatusTone::Info)
        }
        Some(SubmoduleRemoteSyncStatus::Ahead(ahead)) => {
            (khaslana::ui_i18n::format(messages::AHEAD_AHEAD, &[("ahead", &(ahead).to_string())]), SubmoduleStatusTone::Warning)
        }
        Some(SubmoduleRemoteSyncStatus::Diverged { ahead, behind }) => (
            khaslana::ui_i18n::format(messages::DIVERGED_AHEAD_BEHIND, &[("ahead", &(ahead).to_string()), ("behind", &(behind).to_string())]),
            SubmoduleStatusTone::Danger,
        ),
        Some(SubmoduleRemoteSyncStatus::Unavailable(_)) => {
            (khaslana::ui_i18n::text(messages::REMOTE_UNKNOWN).to_string(), SubmoduleStatusTone::Muted)
        }
        Some(SubmoduleRemoteSyncStatus::Unknown | SubmoduleRemoteSyncStatus::Checking) | None => {
            let ready = module.status.is_ready();
            (
                module.status.label().to_string(),
                if ready {
                    SubmoduleStatusTone::Ready
                } else {
                    SubmoduleStatusTone::Warning
                },
            )
        }
    }
}

fn submodule_local_issue_label(status: &SubmoduleState) -> Option<&'static str> {
    if !status.initialized {
        Some(khaslana::ui_i18n::text(messages::NOT_INITIALIZED))
    } else if !status.checked_out {
        Some(khaslana::ui_i18n::text(messages::NOT_CHECKED_OUT))
    } else if status.workdir_modified {
        Some(khaslana::ui_i18n::text(messages::MODIFIED))
    } else if status.workdir_untracked {
        Some(khaslana::ui_i18n::text(messages::UNTRACKED_FILES))
    } else {
        None
    }
}

fn submodule_status_pill(label: String, tone: SubmoduleStatusTone) -> impl IntoElement {
    // 状态色统一走 FEEDBACK_* 配对 token（底/边框/文字三件套），
    // 不再混用旧 COLOR_* 实心状态色与中性弱背景。
    let (bg, border, text) = match tone {
        SubmoduleStatusTone::Ready => (
            ui_theme::FEEDBACK_SUCCESS_BG,
            ui_theme::FEEDBACK_SUCCESS_BORDER,
            ui_theme::FEEDBACK_SUCCESS_TEXT,
        ),
        SubmoduleStatusTone::Info => (
            ui_theme::FEEDBACK_INFO_BG,
            ui_theme::FEEDBACK_INFO_BORDER,
            ui_theme::FEEDBACK_INFO_TEXT,
        ),
        SubmoduleStatusTone::Warning => (
            ui_theme::FEEDBACK_WARNING_BG,
            ui_theme::FEEDBACK_WARNING_BORDER,
            ui_theme::FEEDBACK_WARNING_TEXT,
        ),
        SubmoduleStatusTone::Danger => (
            ui_theme::FEEDBACK_ERROR_BG,
            ui_theme::FEEDBACK_ERROR_BORDER,
            ui_theme::FEEDBACK_ERROR_TEXT,
        ),
        SubmoduleStatusTone::Muted => (
            ui_theme::SURFACE_SUNKEN,
            ui_theme::BORDER_MUTED,
            ui_theme::CONTENT_SECONDARY,
        ),
    };
    div()
        .flex_none()
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(rgb(border))
        .bg(rgb(bg))
        .text_color(rgb(text))
        .text_size(px(ui_theme::TYPE_META))
        .font_weight(gpui::FontWeight::BOLD)
        .child(label)
}

fn short_oid(oid: &str) -> &str {
    oid.get(..8).unwrap_or(oid)
}

#[cfg(test)]
#[path = "tests/submodule_view.rs"]
mod tests;

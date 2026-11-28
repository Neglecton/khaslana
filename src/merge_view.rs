//! IDEA 风格的普通合并状态条、完成和中止交互。

#[path = "ui_resources/merge_view_messages.rs"]
mod messages;

use gpui::{Context, IntoElement, div, prelude::*, px};
use khaslana::CommitMessage;

use crate::ui::components::dialog_actions;
use crate::ui::theme::rgb;
use crate::{DialogState, RepoTabState, RepositoryView, ui::theme as ui_theme};

pub(crate) fn merge_banner_message(conflict_count: usize) -> Option<String> {
    (conflict_count > 0).then(|| khaslana::ui_i18n::format(messages::MERGE_IN_PROGRESS_CONFLICT_COUNT_CONFLICTS_TO_RESOLVE, &[("conflict_count", &(conflict_count).to_string())]))
}

pub(crate) fn merge_can_finish(
    merge_in_progress: bool,
    conflict_count: usize,
    busy: bool,
    message: &str,
) -> bool {
    merge_in_progress && conflict_count == 0 && !busy && !message.trim().is_empty()
}

pub(crate) fn merge_commit_button_label(merge_in_progress: bool) -> &'static str {
    if merge_in_progress {
        khaslana::ui_i18n::text(messages::COMPLETE_MERGE)
    } else {
        khaslana::ui_i18n::text(messages::COMMIT)
    }
}

pub(crate) fn merge_allows_disruptive_action(merge_in_progress: bool) -> bool {
    !merge_in_progress
}

fn merge_message_update(
    was_in_progress: bool,
    merge_in_progress: bool,
    merge_message: Option<&str>,
) -> Option<String> {
    if !was_in_progress && merge_in_progress {
        merge_message.map(str::to_string)
    } else if was_in_progress && !merge_in_progress {
        Some(String::new())
    } else {
        None
    }
}

impl RepoTabState {
    pub(crate) fn sync_workflow_merge_message(
        &mut self,
        identity: &crate::WorkflowRunIdentity,
        snapshot: Option<&khaslana::RepositorySnapshot>,
    ) -> bool {
        if !identity.matches_tab(self) {
            return false;
        }
        let Some(snapshot) = snapshot else { return false };
        self.apply_merge_message_transition(
            self.snapshot.as_ref().is_some_and(|snapshot| snapshot.merge_in_progress),
            snapshot.merge_in_progress,
            snapshot.merge_message.as_deref(),
        )
    }

    /// 手动操作与工作流快照共用转换规则，重复刷新不得覆盖用户编辑。
    pub(crate) fn apply_merge_message_transition(
        &mut self,
        was_in_progress: bool,
        merge_in_progress: bool,
        merge_message: Option<&str>,
    ) -> bool {
        let Some(message) = merge_message_update(was_in_progress, merge_in_progress, merge_message) else {
            return false;
        };
        self.commit_message.set_value(message);
        true
    }
}

impl RepositoryView {
    pub(crate) fn merge_in_progress(&self) -> bool {
        self.snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.merge_in_progress)
    }

    /// 合并会话期间阻止启动会改变 HEAD 或覆盖工作区的其他操作。
    pub(crate) fn ensure_no_merge_in_progress(&mut self, action: &str) -> bool {
        if merge_allows_disruptive_action(self.merge_in_progress()) {
            return true;
        }
        self.last_error = Some(khaslana::ui_i18n::encode(messages::A_MERGE_IS_IN_PROGRESS_CANNOT_ACTION_COMPLETE_OR_ABORT, &[("action", &(action).to_string())]));
        false
    }

    pub(crate) fn sync_merge_message_transition(
        &mut self,
        was_in_progress: bool,
        merge_in_progress: bool,
        merge_message: Option<String>,
    ) {
        let updated = self.active_tab_state_mut().apply_merge_message_transition(
            was_in_progress, merge_in_progress, merge_message.as_deref(),
        );
        if updated && !merge_in_progress {
            self.scroll_handle("commit-message-input-scroll")
                .set_offset(gpui::point(px(0.0), px(0.0)));
        }
    }

    pub(crate) fn finish_merge(&mut self) {
        let message = self.commit_message.value.trim().to_string();
        if message.is_empty() {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::ENTER_A_MERGE_COMMIT_MESSAGE, &[]));
            return;
        }
        if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.conflicts.is_empty())
        {
            self.last_error = Some(khaslana::ui_i18n::encode(messages::UNRESOLVED_CONFLICT_FILES_REMAIN_CANNOT_COMPLETE_THE_MERGE, &[]));
            return;
        }
        self.with_repo_blocking(crate::operation_ui_resources::MERGE_COMPLETED, move |service, repo| {
            service.finish_merge(repo, &CommitMessage::new(message))
        });
    }

    pub(crate) fn open_abort_merge_confirm_dialog(&mut self) {
        self.close_popups();
        self.active_dialog = Some(DialogState::ConfirmAbortMerge);
        self.last_error = None;
    }

    pub(crate) fn confirm_abort_merge(&mut self) {
        self.close_dialog();
        self.with_repo_blocking(crate::operation_ui_resources::MERGE_ABORTED, move |service, repo| {
            service.abort_merge(repo)
        });
    }

    pub(crate) fn render_merge_banner(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let snapshot = self.snapshot.as_ref()?;
        if !snapshot.merge_in_progress {
            return None;
        }

        let conflict_count = snapshot.conflicts.len();
        let message = merge_banner_message(conflict_count)?;
        Some(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .mb(px(ui_theme::SPACE_2))
                // 页面容器透明后，状态条是浮在环境底色上的独立实体：
                // 用圆角 + 留白与下方分栏分隔，不再画贯穿的底边线。
                .rounded(px(ui_theme::RADIUS_MD))
                .border_1()
                .border_color(rgb(ui_theme::FEEDBACK_WARNING_BORDER))
                .bg(rgb(ui_theme::FEEDBACK_WARNING_BG))
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))
                        .child(message),
                )
                .child(self.primary_button(
                    khaslana::ui_i18n::text(messages::RESOLVE_CONFLICTS_WITH_IDEA),
                    !self.busy,
                    |this, _, _| this.resolve_selected_conflict_with_intellij_idea(),
                    cx,
                )),
        )
    }

    pub(crate) fn render_confirm_abort_merge_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.dialog_panel(khaslana::ui_i18n::text(messages::ABORT_MERGE), cx)
            .w(px(520.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::text(messages::ABORT_THE_CURRENT_MERGE)),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
                    .child(khaslana::ui_i18n::text(messages::ALL_CHANGES_FROM_THIS_MERGE_INCLUDING_COMPLETED_CONFLICT_RESOLUTIONS_WILL)),
            )
            .child(
                dialog_actions()
                    .child(self.button(khaslana::ui_i18n::text(messages::CANCEL), !self.busy, |this, _, _| this.close_dialog(), cx))
                    .child(self.danger_button(
                        khaslana::ui_i18n::text(messages::ABORT_MERGE),
                        !self.busy,
                        |this, _, _| this.confirm_abort_merge(),
                        cx,
                    )),
            )
    }
}

#[cfg(test)]
#[path = "tests/merge_view.rs"]
mod tests;

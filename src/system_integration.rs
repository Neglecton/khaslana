//! 资源管理器的开关属于当前 Windows 用户，可能被另一份 Klado 改写。
use crate::settings_center::{settings_group_heading, settings_switch_row};
use crate::system::explorer;
use crate::{RepositoryView, TaskKind, UiEvent, send_ui_event};
use gpui::{App, Context};
use gpui_kit::component::setting::SettingGroup;
use khaslana::ui_i18n::{encode, text};

#[path = "ui_resources/explorer_messages.rs"]
pub(crate) mod messages;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Read,
    Set(bool),
    RefreshLabel,
}

#[derive(Default)]
pub(crate) struct ExplorerMenu {
    enabled: bool,
    running: bool,
    pending: Option<Action>,
}

#[derive(Clone, Debug)]
pub(crate) struct MenuResult {
    enabled: Option<bool>,
    error: Option<String>,
}

impl RepositoryView {
    pub(crate) fn settings_system_groups(&self, cx: &mut Context<Self>) -> Vec<SettingGroup> {
        let reader = cx.entity();
        let writer = reader.clone();
        let switch = settings_switch_row(
            text(messages::SWITCH),
            Some(text(if self.explorer_menu.running {
                messages::BUSY
            } else {
                messages::HINT
            })),
            move |cx: &App| reader.read(cx).explorer_menu.enabled,
            move |value, cx| {
                writer.update(cx, |this, cx| {
                    this.request_explorer_menu(Action::Set(value));
                    cx.notify();
                });
            },
        )
        .disabled(self.explorer_menu.running)
        .keywords([
            text(messages::SWITCH),
            "右键菜单",
            "资源管理器",
            "context menu",
            "File Explorer",
        ]);
        vec![
            SettingGroup::new()
                .item(settings_group_heading(text(messages::EXPLORER), None))
                .item(switch),
        ]
    }

    pub(crate) fn read_explorer_menu(&mut self) {
        self.request_explorer_menu(Action::Read);
    }

    pub(crate) fn refresh_explorer_language(&mut self) {
        self.request_explorer_menu(Action::RefreshLabel);
    }

    fn request_explorer_menu(&mut self, action: Action) {
        // 串行读写。切语言时必须等前一次写入完成，再按最新语言核对归属。
        if self.explorer_menu.running {
            if action == Action::RefreshLabel
                || self.explorer_menu.pending.is_none() && action == Action::Read
            {
                self.explorer_menu.pending = Some(action);
            }
            return;
        }
        self.explorer_menu.running = true;
        let label = text(messages::OPEN);
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let result = std::panic::catch_unwind(|| match action {
                Action::Read => explorer::enabled(),
                Action::Set(value) => explorer::set_enabled(value, label),
                Action::RefreshLabel => explorer::refresh_label(label),
            });
            let result = match result {
                Ok(Ok(enabled)) => MenuResult {
                    enabled: Some(enabled),
                    error: None,
                },
                Ok(Err(error)) => MenuResult {
                    enabled: if action == Action::Read {
                        None
                    } else {
                        explorer::enabled().ok()
                    },
                    error: Some(error.to_string()),
                },
                Err(panic) => MenuResult {
                    enabled: None,
                    error: Some(crate::tasks::panic_message(panic)),
                },
            };
            send_ui_event(&tx, UiEvent::ExplorerMenuUpdated(result));
        });
    }

    pub(crate) fn finish_explorer_menu(&mut self, result: MenuResult, cx: &mut Context<Self>) {
        self.explorer_menu.running = false;
        if let Some(value) = result.enabled {
            self.explorer_menu.enabled = value;
        }
        if let Some(error) = result.error {
            self.notify_error(encode(messages::MENU_FAILED, &[("error", &error)]), cx);
        }
        if let Some(action) = self.explorer_menu.pending.take() {
            self.request_explorer_menu(action);
        }
    }
}

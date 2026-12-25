use khaslana::types::domain_ui_resources;
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{IsIconic, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow},
};

const SHOW_MENU_ID: &str = "khaslana-tray-show";
const EXIT_MENU_ID: &str = "khaslana-tray-exit";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TrayAction {
    Show,
    Exit,
}

/// Windows 系统托盘及主窗口句柄的轻量封装。
///
/// 托盘图标必须在 GPUI 所在的 Win32 消息循环线程创建，因此由 `RepositoryView`
/// 在 UI 线程持有；事件则在已有的 UI tick 中轮询，避免额外启动消息循环。
pub(crate) struct TrayController {
    _icon: TrayIcon,
    show_menu_id: MenuId,
    exit_menu_id: MenuId,
    show_item: MenuItem,
    exit_item: MenuItem,
}

impl TrayController {
    pub(crate) fn new() -> Result<Self, String> {
        let show_item = MenuItem::with_id(SHOW_MENU_ID, khaslana::ui_i18n::text(domain_ui_resources::SHOW_MAIN_WINDOW), true, None);
        let exit_item = MenuItem::with_id(EXIT_MENU_ID, khaslana::ui_i18n::text(domain_ui_resources::QUIT_KHASLANA), true, None);
        let menu = Menu::with_items(&[&show_item, &exit_item])
            .map_err(|error| khaslana::ui_i18n::format(domain_ui_resources::FAILED_TO_CREATE_THE_TRAY_MENU, &[("error", &format!("{}", error))]))?;
        // app.rc 将应用图标以资源编号 1 嵌入，可直接复用而无需运行时文件路径。
        let icon = Icon::from_resource(1, Some((32, 32)))
            .map_err(|error| khaslana::ui_i18n::format(domain_ui_resources::FAILED_TO_LOAD_THE_TRAY_ICON, &[("error", &format!("{}", error))]))?;
        let tray_icon = TrayIconBuilder::new()
            .with_tooltip(khaslana::APP_NAME)
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .map_err(|error| khaslana::ui_i18n::format(domain_ui_resources::FAILED_TO_CREATE_THE_SYSTEM_TRAY_ICON, &[("error", &format!("{}", error))]))?;

        Ok(Self {
            _icon: tray_icon,
            show_menu_id: show_item.id().clone(),
            exit_menu_id: exit_item.id().clone(),
            show_item,
            exit_item,
        })
    }

    /// 只更新标签，保留原生菜单实例、业务 ID 与托盘事件连接。
    pub(crate) fn refresh_language(&self) {
        self.show_item.set_text(khaslana::ui_i18n::text(domain_ui_resources::SHOW_MAIN_WINDOW));
        self.exit_item.set_text(khaslana::ui_i18n::text(domain_ui_resources::QUIT_KHASLANA));
    }

    pub(crate) fn hide_window(&mut self, window: &Window) -> Result<(), String> {
        let hwnd = window_hwnd(window)?;
        // SAFETY：句柄来自当前仍存活的 GPUI 主窗口，调用发生在其 UI 线程。
        unsafe {
            ShowWindow(hwnd, SW_HIDE);
        }
        Ok(())
    }

    pub(crate) fn next_action(&self) -> Option<TrayAction> {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == self.show_menu_id {
                return Some(TrayAction::Show);
            }
            if event.id == self.exit_menu_id {
                return Some(TrayAction::Exit);
            }
        }

        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => return Some(TrayAction::Show),
                _ => {}
            }
        }
        None
    }
}

/// 托盘创建失败时，重复启动仍应能唤起主窗口。
pub(crate) struct MainWindow(HWND);

impl MainWindow {
    pub(crate) fn attach(window: &Window) -> Result<Self, String> {
        window_hwnd(window).map(Self)
    }

    pub(crate) fn show(&self) {
        // 句柄与主窗口同生命周期。只还原最小化窗口，避免重复启动取消最大化。
        unsafe {
            let mode = if IsIconic(self.0) != 0 { SW_RESTORE } else { SW_SHOW };
            ShowWindow(self.0, mode);
            SetForegroundWindow(self.0);
        }
    }
}

fn window_hwnd(window: &Window) -> Result<HWND, String> {
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| khaslana::ui_i18n::format(domain_ui_resources::FAILED_TO_READ_THE_MAIN_WINDOW_HANDLE, &[("error", &format!("{}", error))]))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(handle.hwnd.get() as HWND),
        _ => Err(khaslana::ui_i18n::text(domain_ui_resources::THE_CURRENT_WINDOW_IS_NOT_A_WIN32_WINDOW_CANNOT_MINIMIZE_TO_THE_SYSTEM_TRAY).to_string()),
    }
}

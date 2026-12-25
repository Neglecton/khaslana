//! Windows GUI 的首次启动、重复启动和应用主动重启共用同一组目录参数。
use super::{explorer, instance};
use crate::system_integration::messages;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

const OPEN_DIRECTORY: &str = "--open-directory";
const RESTART_AFTER: &str = "--restart-after";

#[derive(Debug, Default)]
struct Arguments {
    directories: Vec<PathBuf>,
    parent: Option<u32>,
}

fn parse(mut args: impl Iterator<Item = OsString>) -> io::Result<Arguments> {
    let mut parsed = Arguments::default();
    while let Some(arg) = args.next() {
        if arg == OPEN_DIRECTORY {
            let path = args
                .next()
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .ok_or(io::ErrorKind::InvalidInput)?;
            parsed.directories.push(path);
        } else if arg == RESTART_AFTER {
            let pid = args
                .next()
                .and_then(|value| value.to_str()?.parse::<u32>().ok())
                .filter(|pid| *pid != 0 && *pid != std::process::id())
                .ok_or(io::ErrorKind::InvalidInput)?;
            parsed.parent = Some(pid);
        }
    }
    Ok(parsed)
}

pub(crate) fn prepare(
    args: impl Iterator<Item = OsString>,
) -> io::Result<Option<(instance::Instance, Vec<PathBuf>)>> {
    let arguments = parse(args)?;
    if let Some(pid) = arguments.parent {
        // 应用主动重启时，旧窗口尚未退出，不能把请求转交回旧进程。
        instance::wait_for_exit(pid)?;
    }
    Ok(instance::enter(&arguments.directories)?.map(|guard| (guard, arguments.directories)))
}

pub(crate) fn fail(error: io::Error) -> ! {
    // 转交失败发生在创建 GPUI 窗口之前，不能再开一个数据库连接读取语言偏好。
    let language = khaslana::language::UiLanguagePreference::System.resolve();
    let message = khaslana::ui_i18n::format_in(
        language,
        messages::LAUNCH_FAILED,
        &[("error", &error.to_string())],
    );
    rfd::MessageDialog::new()
        .set_title(khaslana::APP_NAME)
        .set_description(message)
        .set_level(rfd::MessageLevel::Error)
        .show();
    std::process::exit(1);
}

pub(crate) fn restart(exe: &Path, directories: &[PathBuf]) -> io::Result<()> {
    let mut command = Command::new(exe);
    command.arg(RESTART_AFTER).arg(std::process::id().to_string());
    for directory in directories {
        command.arg(OPEN_DIRECTORY).arg(directory);
    }
    command.spawn().map(|_| ())
}

pub(crate) fn apply_relocation(directories: &[PathBuf]) {
    khaslana::storage::apply_pending_exe_relocation_with(|target| {
        let previous = std::env::current_exe()?;
        restart(target, directories)?;
        if let Err(error) = explorer::relocate(&previous, target) {
            tracing::warn!("搬迁后更新资源管理器菜单失败：{error}");
        }
        Ok(())
    });
}

#[cfg(test)]
#[path = "../tests/launch.rs"]
mod tests;

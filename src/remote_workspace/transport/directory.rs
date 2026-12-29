//! SFTP 与只读后备共用同一套远程路径规则，不能用本机 Path::join 解释另一系统的盘符。
use super::{
    DISCONNECTED, Deadline, DirectoryListing, ErrorCode, INVALID_ARGUMENT, LIMIT, LIST_FAILED,
    MAX_PATH, Result, Session, commands, error, execute_with_denial,
};
use std::path::{Path, PathBuf};

const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_DIRECTORIES: usize = 20_000;

fn drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(super) fn normalize(path: &str, windows: bool) -> Result<String> {
    if path.len() > MAX_PATH || path.contains('\0') {
        return Err(error(INVALID_ARGUMENT));
    }
    if !windows {
        return Ok(path.to_owned());
    }
    let path = path.replace('\\', "/");
    let path = path.strip_prefix('/').filter(|p| drive(p)).unwrap_or(&path);
    if drive(path) {
        if path.len() == 2 {
            return Ok(format!("{path}/"));
        }
        if !path[2..].starts_with('/') || path[2..].contains(':') {
            return Err(error(INVALID_ARGUMENT));
        }
    } else if path.contains(':') || (path.starts_with('/') && path != "/") {
        // 禁止把 UNC、设备名或相对某一盘当前目录的路径转换成本机或网络位置。
        return Err(error(INVALID_ARGUMENT));
    }
    Ok(path.to_owned())
}

fn sftp_path(path: &str, windows: bool) -> String {
    if path.is_empty() {
        ".".into()
    } else if windows && drive(path) {
        format!("/{path}")
    } else {
        path.to_owned()
    }
}

struct Listing {
    value: DirectoryListing,
    windows: bool,
    remaining: usize,
}

impl Listing {
    fn new(path: &str, windows: bool) -> Result<Self> {
        let mut path = normalize(path, windows)?;
        if !(path.starts_with('/') || windows && drive(&path)) {
            return Err(error(LIST_FAILED));
        }
        let root_len = if windows && drive(&path) { 3 } else { 1 };
        path.truncate(path.trim_end_matches('/').len().max(root_len));
        Ok(Self {
            remaining: MAX_BYTES - path.len(),
            value: DirectoryListing {
                path,
                directories: Vec::new(),
            },
            windows,
        })
    }

    fn child(&self, name: &str) -> Result<String> {
        if self.windows && self.value.path == "/" {
            let drive_name = name.trim_end_matches(['/', '\\']);
            if drive_name.len() != 2 || !drive(drive_name) {
                return Err(error(LIST_FAILED));
            }
            return Ok(format!("{drive_name}/"));
        }
        if matches!(name, "" | "." | "..")
            || name.contains(['/', '\0'])
            || (self.windows && name.contains(['\\', ':']))
        {
            return Err(error(LIST_FAILED));
        }
        let base = self.value.path.trim_end_matches('/');
        if base.len() + 1 + name.len() > MAX_PATH {
            return Err(error(LIST_FAILED));
        }
        Ok(format!("{base}/{name}"))
    }

    fn push(&mut self, child: String) -> Result<()> {
        if self.value.directories.len() >= MAX_DIRECTORIES || child.len() > self.remaining {
            return Err(error(LIMIT));
        }
        self.remaining -= child.len();
        self.value.directories.push(child);
        Ok(())
    }

    fn finish(mut self) -> DirectoryListing {
        self.value.directories.sort_unstable();
        self.value.directories.dedup();
        self.value
    }
}

pub(super) fn list(
    session: &Session,
    deadline: &Deadline<'_>,
    windows: bool,
    path: &str,
) -> Result<DirectoryListing> {
    // ssh2 0.9.6 在 Windows 上会把反斜杠强制改成 '/'，此处保留 POSIX 文件名的字面值。
    if !(cfg!(windows) && !windows && path.contains('\\'))
        && let Some(value) = list_sftp(session, deadline, windows, path)?
    {
        return Ok(value);
    }
    let output = execute_with_denial(
        session,
        deadline,
        commands::list(windows, path),
        MAX_BYTES,
        LIST_FAILED,
    )?;
    if output.status != 0 {
        return Err(error(LIST_FAILED));
    }
    parse(&output.stdout, windows)
}

fn list_sftp(
    session: &Session,
    deadline: &Deadline<'_>,
    windows: bool,
    path: &str,
) -> Result<Option<DirectoryListing>> {
    let sftp = match deadline.retry(|| session.sftp())? {
        Ok(sftp) => sftp,
        Err(_) => return Ok(None),
    };
    let target = sftp_path(path, windows);
    let canonical = match resolve_path(session, deadline, || sftp.realpath(Path::new(&target)))? {
        Ok(path) => path,
        Err(e) => return handle_sftp_error(e, windows),
    };
    let canonical = canonical.to_str().ok_or_else(|| error(LIST_FAILED))?;
    let mut listing = match Listing::new(canonical, windows) {
        Ok(listing) => listing,
        Err(_) => return Ok(None),
    };
    let mut dir = match deadline.retry(|| sftp.opendir(Path::new(&target)))? {
        Ok(dir) => dir,
        Err(e) => return handle_sftp_error(e, windows),
    };
    loop {
        let (name, stat) = match read_path(|| deadline.retry(|| dir.readdir()))? {
            Ok(entry) => entry,
            Err(e) if e.code() == ErrorCode::Session(libssh2_sys::LIBSSH2_ERROR_FILE) => break,
            Err(e) => return handle_sftp_error(e, false),
        };
        let name = name.to_str().ok_or_else(|| error(LIST_FAILED))?;
        if matches!(name, "." | "..") || stat.is_file() {
            continue;
        }
        let full = listing.child(name)?;
        let is_dir = if stat.file_type().is_symlink() || stat.perm.is_none() {
            let path = sftp_path(&full, windows);
            if cfg!(windows) && !windows && path.contains('\\') {
                return Ok(None);
            }
            match deadline.retry(|| sftp.stat(Path::new(&path)))? {
                Ok(target) => target.is_dir(),
                Err(e) if matches!(e.code(), ErrorCode::SFTP(_)) => false,
                Err(_) => return Err(error(DISCONNECTED)),
            }
        } else {
            stat.is_dir()
        };
        if is_dir {
            listing.push(full)?;
        }
    }
    deadline.channel(|| dir.close())?;
    Ok(Some(listing.finish()))
}

// ssh2 0.9.6 的 realpath 每次从 128 字节开始扩容。若第二次请求返回 EAGAIN，
// 从外层重试会丢掉扩容后的缓冲区，即使输入是「.」也可能一直读不到长主目录。
// with_session 已独占会话，仅在这次只读解析中让 libssh2 等待响应，随后恢复非阻塞模式。
pub(super) fn resolve_path(
    session: &Session,
    deadline: &Deadline<'_>,
    mut realpath: impl FnMut() -> std::result::Result<PathBuf, ssh2::Error>,
) -> Result<std::result::Result<PathBuf, ssh2::Error>> {
    struct Restore<'a> {
        session: &'a Session,
        blocking: bool,
        timeout: u32,
    }
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.session.set_blocking(self.blocking);
            self.session.set_timeout(self.timeout);
        }
    }

    let _restore = Restore { session, blocking: session.is_blocking(), timeout: session.timeout() };
    session.set_blocking(true);
    let mut wait_ms = 500;
    loop {
        deadline.check()?;
        // 慢链路允许加长单次等待，仍要定期检查取消，共用本次目录枚举的截止时间。
        let remaining = deadline.end.saturating_duration_since(std::time::Instant::now());
        session.set_timeout(remaining.as_millis().clamp(1, wait_ms) as u32);
        let result = read_path(|| Ok(realpath()))?;
        deadline.check()?;
        match result {
            Err(e) if e.code() == ErrorCode::Session(libssh2_sys::LIBSSH2_ERROR_TIMEOUT) => {
                wait_ms = (wait_ms * 2).min(2_000);
            }
            other => return Ok(other),
        }
    }
}

fn handle_sftp_error(e: ssh2::Error, windows: bool) -> Result<Option<DirectoryListing>> {
    use libssh2_sys::*;
    match e.code() {
        ErrorCode::SFTP(LIBSSH2_FX_OP_UNSUPPORTED) => Ok(None),
        // 部分 Windows 服务能启动 SFTP，但不提供虚拟盘符根或 /C:/ 映射。
        ErrorCode::SFTP(LIBSSH2_FX_NO_SUCH_FILE | LIBSSH2_FX_NO_SUCH_PATH | LIBSSH2_FX_FAILURE)
            if windows =>
        {
            Ok(None)
        }
        ErrorCode::SFTP(LIBSSH2_FX_NO_CONNECTION | LIBSSH2_FX_CONNECTION_LOST) => {
            Err(error(DISCONNECTED))
        }
        ErrorCode::SFTP(_) => Err(error(LIST_FAILED)),
        ErrorCode::Session(_) => Err(error(DISCONNECTED)),
    }
}

// ssh2 0.9.6 在 Windows 的 mkpath 对非 UTF-8 名称会 panic。将错误限制在当前目录请求内。
fn read_path<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    #[cfg(windows)]
    {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| error(LIST_FAILED))?
    }
    #[cfg(not(windows))]
    {
        f()
    }
}

pub(super) fn parse(bytes: &[u8], windows: bool) -> Result<DirectoryListing> {
    let text = std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.strip_suffix('\0'))
        .ok_or_else(|| error(LIST_FAILED))?;
    let mut names = text.split('\0');
    let mut listing = Listing::new(names.next().unwrap_or_default(), windows)?;
    for name in names {
        listing.push(listing.child(name)?)?;
    }
    Ok(listing.finish())
}

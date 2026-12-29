//! 设备端 Git 只通过 RemoteExecutor 访问。工作树根、文件名和引用始终是设备端数据，
//! 不经过宿主系统的 Path 规范化，也不从显示用的文本还原命令参数。

use crate::remote_workspace::{CommandOutput, RemoteExecutor};
use crate::types::{GitError, Result, domain_ui_resources as domain};
use crate::ui_i18n::{LocalizedMessage, UiMessage};

mod diff;
mod history;
mod messages;
mod refs;
mod status;
mod write;

pub use diff::{commit_diff, diff};
pub use history::{commit_files, history};
pub use refs::sync_for_remote;
pub use status::{RemoteRevision, RemoteSnapshot, snapshot};
pub use write::{WriteAction, push_after_commit, write};

fn error(message: UiMessage) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, &[]))
}

fn malformed() -> GitError {
    error(messages::MALFORMED)
}

fn text(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| error(messages::ENCODING))
}

fn line(bytes: &[u8]) -> Result<&str> {
    let value = text(bytes.strip_suffix(b"\n").ok_or_else(malformed)?)?;
    if value.contains(['\n', '\r', '\0']) || value.is_empty() {
        return Err(malformed());
    }
    Ok(value)
}

// 空输出代表零条记录。末尾 NUL 丢失必须报错，避免把截断的路径交给写操作。
fn records(bytes: &[u8]) -> Result<impl Iterator<Item = &[u8]>> {
    if !bytes.is_empty() && !bytes.ends_with(&[0]) {
        return Err(malformed());
    }
    Ok(bytes
        .split_inclusive(|&b| b == 0)
        .map(|r| &r[..r.len() - 1]))
}

fn oid(value: &str) -> Result<&str> {
    if !matches!(value.len(), 40 | 64)
        || !value.bytes().all(|b| b.is_ascii_hexdigit())
        || value.bytes().all(|b| b == b'0')
    {
        return Err(error(domain::INVALID_OID));
    }
    Ok(value)
}

fn check_path(path: &str) -> Result<()> {
    if path.contains('\0')
        || path
            .split('/')
            .any(|s| matches!(s, "" | "." | "..") || s.eq_ignore_ascii_case(".git"))
        || matches!(
            path.as_bytes(),
            [b'a'..=b'z' | b'A'..=b'Z', b':', b'/' | b'\\', ..]
        )
    {
        return Err(error(messages::PATH));
    }
    Ok(())
}

fn check_remote(remote: &str) -> Result<()> {
    if remote.contains(['\0', '=']) || remote.trim() != remote || remote == "." {
        return Err(error(messages::REMOTE));
    }
    super::validate_remote_name(remote)
}

pub(super) struct Git<'a> {
    exec: &'a dyn RemoteExecutor,
    root: &'a str,
}

impl<'a> Git<'a> {
    fn new(exec: &'a dyn RemoteExecutor, root: &'a str) -> Result<Self> {
        if root.is_empty() || root.contains(['\0', '\r', '\n']) {
            return Err(error(messages::ROOT));
        }
        Ok(Self { exec, root })
    }

    // 传输错误直接上交。尤其是写操作，断开连接并不表示 Git 未执行。
    fn raw(&self, args: &[&str], stdin: &[u8]) -> Result<CommandOutput> {
        self.exec.git(self.root, args, stdin)
    }

    fn regular_file_size(&self, path: &str) -> Result<u64> {
        check_path(path)?;
        self.exec
            .regular_file_size(self.root, path)?
            .ok_or_else(|| error(messages::SPECIAL))
    }

    fn regular_files(&self, paths: &[&str]) -> Result<Vec<bool>> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        for path in paths {
            check_path(path)?;
        }
        let flags = self.exec.regular_files(self.root, paths)?;
        if flags.len() != paths.len() {
            return Err(malformed());
        }
        Ok(flags)
    }

    fn input(&self, args: &[&str], stdin: &[u8]) -> Result<Vec<u8>> {
        let output = self.raw(args, stdin)?;
        if output.status != 0 {
            let args = match args {
                ["-c", _, rest @ ..] => rest,
                _ => args,
            };
            if let [command @ ("commit" | "push" | "fetch"), ..] = args {
                return Err(command_failure(command, &output));
            }
        }
        checked(output)
    }

    pub(super) fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        self.input(args, &[])
    }

    // 仅用于明确以退出码 1 表示未匹配的查询。
    fn optional(&self, args: &[&str]) -> Result<Option<Vec<u8>>> {
        let output = self.raw(args, &[])?;
        if output.status == 1 && output.stdout.is_empty() && output.stderr.is_empty() {
            Ok(None)
        } else {
            checked(output).map(Some)
        }
    }

    fn layout(&self) -> Result<(String, String, bool)> {
        let result = self.raw(
            &[
                "rev-parse",
                "--is-inside-work-tree",
                "--is-bare-repository",
                "--show-toplevel",
                "--absolute-git-dir",
                "--show-prefix",
            ],
            &[],
        )?;
        if result.stdout.starts_with(b"false\ntrue\n") {
            return Err(error(domain::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE));
        }
        if result.status != 0 {
            return Err(error(messages::ROOT));
        }
        let output = result.stdout;
        let mut fields = text(&output)?.split_terminator('\n');
        if fields.next() != Some("true") || fields.next() != Some("false") {
            return Err(error(messages::ROOT));
        }
        let root = fields.next().ok_or_else(malformed)?;
        let dir = fields.next().ok_or_else(malformed)?;
        let at_root = fields.next().ok_or_else(malformed)?.is_empty();
        if fields.next().is_some()
            || !output.ends_with(b"\n")
            || [root, dir]
                .iter()
                .any(|p| p.is_empty() || p.contains(['\0', '\r']))
        {
            return Err(error(messages::ROOT));
        }
        Ok((root.to_owned(), dir.to_owned(), at_root))
    }
}

fn command_failure(command: &str, output: &CommandOutput) -> GitError {
    // 原始诊断既可能含令牌也可能被设备本地化。只用常见诊断细分提示，
    // 其余按命令提供可执行的排查建议，不从错误文案推断操作是否成功或重试。
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let matches = |needles: &[&str]| needles.iter().any(|s| stderr.contains(s));
    let message = if command == "commit" {
        if matches(&[
            "identity unknown",
            "user.email",
            "auto-detect email",
            "user.name",
        ]) {
            return error(messages::IDENTITY);
        }
        messages::COMMIT_FAILED
    } else {
        if matches(&[
            "authentication failed",
            "could not read username",
            "could not read password",
            "permission denied",
            "terminal prompts disabled",
            "access denied",
            "publickey",
        ]) {
            return error(messages::AUTH);
        }
        if command == "push"
            && (matches(&["non-fast-forward", "[rejected]"])
                || output
                    .stdout
                    .split(|&b| b == b'\n')
                    .any(|line| line.starts_with(b"!\t")))
        {
            return error(messages::REJECTED);
        }
        messages::SYNC_FAILED
    };
    GitError::Localized(LocalizedMessage::new(
        message,
        &[("status", &output.status.to_string())],
    ))
}

fn checked(output: CommandOutput) -> Result<Vec<u8>> {
    if output.status != 0 {
        // Git 的 stderr 可能含远端 URL、认证参数或钩子输出，不写入状态或日志。
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::FAILED,
            &[("status", &output.status.to_string())],
        )));
    }
    Ok(output.stdout)
}

pub fn open(exec: &dyn RemoteExecutor, root: &str) -> Result<String> {
    let (top, _, _) = Git::new(exec, root)?.layout()?;
    Ok(top)
}

#[cfg(test)]
#[path = "../tests/git/remote_workspace.rs"]
mod tests;

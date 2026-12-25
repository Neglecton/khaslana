//! 传输层共用的对象格式校验及 libgit2 1.9.8 智能推送适配。
use std::ffi::{CString, c_char, c_int};

use git2::{Binding, ObjectFormat, PushOptions, Repository};

use super::{GitService, preflight_worktree_write, submodule};
use crate::types::{GitError, RemoteName, Result, domain_ui_resources as messages};
use crate::ui_i18n::LocalizedMessage;

unsafe extern "C" {
    fn klado_push(
        remote: *mut libgit2_sys::git_remote,
        refspec: *mut c_char,
        options: *mut libgit2_sys::git_push_options,
        protocol: c_int,
        uploaded: *mut c_int,
    ) -> c_int;
}

fn mismatch(local: ObjectFormat, remote: ObjectFormat) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        messages::REMOTE_OBJECT_FORMAT_MISMATCH,
        &[("local", local.str()), ("remote", remote.str())],
    ))
}

pub(crate) fn check_source(repo: &Repository, url: &str) -> Result<()> {
    if let Some(format) = submodule::local_source(url)?
        && format != repo.object_format()
    {
        return Err(mismatch(repo.object_format(), format));
    }
    Ok(())
}

pub(crate) fn transfer_error(error: git2::Error) -> GitError {
    // 仅转换 1.9.8 的 git_remote__ensure_oid_type 诊断，保留证书和认证错误。
    for (local, remote) in [(ObjectFormat::Sha1, ObjectFormat::Sha256), (ObjectFormat::Sha256, ObjectFormat::Sha1)] {
        if error.message() == format!("the remote uses {} object ids, but the repository uses {}", remote.str(), local.str()) {
            return mismatch(local, remote);
        }
    }
    error.into()
}

pub(super) fn after_push(error: impl std::fmt::Display) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        messages::PUSH_LOCAL_UPDATE_FAILED, &[("detail", &error.to_string())],
    ))
}

// 与 smart_push.c 的子传输选择保持一致。SHA-1 和本地传输无需修改协议包。
fn push_protocol(format: ObjectFormat, url: &str) -> Result<c_int> {
    if format == ObjectFormat::Sha1 { return Ok(0); }
    let scheme = url.split_once("://").map(|(scheme, _)| scheme).unwrap_or_default();
    if scheme.eq_ignore_ascii_case("git") { return Ok(1); }
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") { return Ok(2); }
    if crate::ssh_host_trust::SshEndpoint::from_url(url)?.is_some() { return Ok(3); }
    Ok(0)
}

pub(crate) fn upload(
    remote: &git2::Remote<'_>,
    format: ObjectFormat,
    refspec: &str,
    options: &PushOptions<'_>,
) -> Result<()> {
    let invalid = || GitError::Localized(LocalizedMessage::new(messages::INVALID_PUSH_REQUEST, &[]));
    let (_, target) = refspec.split_once(':').ok_or_else(invalid)?;
    let protocol = push_protocol(format, remote.pushurl()?.unwrap_or(remote.url()?))?;
    let mut spec = CString::new(refspec).map_err(|_| invalid())?.into_bytes_with_nul();
    let mut uploaded = 0;
    // 回调、认证上下文、refspec 和远端句柄均覆盖这次同步调用的整个生命周期。
    let code = unsafe {
        klado_push(remote.raw(), spec.as_mut_ptr().cast(), &mut options.raw(), protocol, &mut uploaded)
    };
    if code >= 0 {
        if uploaded == 1 { return Ok(()); }
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::PUSH_UNCONFIRMED, &[("reference", target)],
        )));
    }
    let error = git2::Error::last_error(code);
    if uploaded == 1 { return Err(after_push(error)); }
    let msg = error.message();
    if error.code() == git2::ErrorCode::NotFastForward
        || (uploaded == -1 && (msg.contains("non-fast-forward") || msg.contains("fetch first")))
    {
        return Err(GitError::Localized(LocalizedMessage::new(messages::NON_FAST_FORWARD_PUSH, &[])));
    }
    if uploaded == -1 {
        let name = target.strip_prefix("refs/heads/").or_else(|| target.strip_prefix("refs/tags/")).unwrap_or(target);
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::REMOTE_REJECTED_PUSH_TO, &[("name", name), ("msg", msg)],
        )));
    }
    if msg == "Invalid Git receive-pack command packet" { return Err(invalid()); }
    Err(transfer_error(error))
}

impl GitService {
    pub(crate) fn source_format(
        &self,
        remote: &mut git2::Remote<'_>,
        parent: Option<&Repository>,
    ) -> Result<ObjectFormat> {
        let url = remote.url()?.to_owned();
        if let Some(format) = submodule::local_source(&url)? {
            return Ok(format);
        }
        let mut connection = remote.connect_auth(
            git2::Direction::Fetch,
            Some(self.remote_callbacks_for_url(parent, Some(&url))),
            self.proxy_options_for_remote(Some(&url))?,
        )?;
        Ok(connection.remote().object_format()?)
    }

    pub(super) fn push_refspec(&self, repo: &Repository, name: &RemoteName, refspec: String) -> Result<()> {
        preflight_worktree_write(repo)?;
        let _context = self.set_remote_context(repo, name);
        let remote = repo.find_remote(&name.0)?;
        let url = remote.pushurl()?.unwrap_or(remote.url()?);
        check_source(repo, url)?;
        let mut options = PushOptions::new();
        options.remote_callbacks(self.remote_callbacks_for_url(Some(repo), Some(url)));
        self.apply_push_proxy(&mut options, Some(url))?;
        upload(&remote, repo.object_format(), &refspec, &options)
    }
}

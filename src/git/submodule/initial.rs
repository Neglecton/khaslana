//! libgit2 1.9.8 的 git_submodule_update 在克隆后才检查 gitlink 的对象格式，
//! 而克隆失败的清理还会使用相对路径。首次获取必须与用户工作树及进程当前目录隔离。

use std::ffi::{CString, c_char, c_int};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use git2::{Binding, Repository, Submodule, build::CheckoutBuilder};

use crate::git::{GitService, ensure_worktree_relative_path, worktree_compat};
use crate::types::{GitError, Result, domain_ui_resources as messages};
use crate::ui_i18n::LocalizedMessage;

// git2 0.21 尚未包装 include/git2/submodule.h 中的公开解析接口。
unsafe extern "C" {
    fn git_submodule_resolve_url(
        out: <git2::Buf as Binding>::Raw,
        repo: <Repository as Binding>::Raw,
        url: *const c_char,
    ) -> c_int;
}

pub(super) fn resolved_url(repo: &Repository, module: &Submodule<'_>, name: &str) -> Result<String> {
    let raw = module.url()?.ok_or_else(|| unsafe_destination(name))?;
    let url = CString::new(raw).map_err(|_| unsafe_destination(name))?;
    let buf = git2::Buf::new();
    // 与 submodule.init 一样由父仓库解析相对 URL，但验证成功前不改写父仓库配置。
    let code = unsafe { git_submodule_resolve_url(buf.raw(), repo.raw(), url.as_ptr()) };
    if code < 0 {
        return Err(git2::Error::last_error(code).into());
    }
    Ok(buf.as_str()?.to_owned())
}

pub(super) fn mismatch(name: &str) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        messages::SUBMODULE_FORMAT_MISMATCH,
        &[("name", name)],
    ))
}

fn unsafe_destination(name: &str) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        messages::SUBMODULE_UNSAFE_DESTINATION,
        &[("name", name)],
    ))
}

fn destination(root: &Path, relative: &Path, name: &str, worktree: bool) -> Result<PathBuf> {
    ensure_worktree_relative_path(
        relative,
        crate::ui_i18n::text(messages::SYNCHRONIZING_RECORDED_SUBMODULE_REVISIONS),
    )?;
    let mut path = root.to_path_buf();
    for component in relative.components() {
        if component.as_os_str().eq_ignore_ascii_case(".git") {
            return Err(unsafe_destination(name));
        }
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if !meta.is_dir() || meta.is_symlink() {
                    return Err(unsafe_destination(name));
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                        return Err(unsafe_destination(name));
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if path.try_exists()? && (!worktree || path.read_dir()?.next().is_some()) {
        return Err(unsafe_destination(name));
    }
    Ok(path)
}

// 普通仓库移动目录后仍能打开子模块。独立 gitdir 跨盘时保留绝对路径。
fn link_path(from: &Path, to: &Path, root: &Path, name: &str) -> Result<String> {
    let path = match (from.strip_prefix(root), to.strip_prefix(root)) {
        (Ok(from), Ok(to)) => from
            .components()
            .map(|_| "..")
            .collect::<PathBuf>()
            .join(to),
        _ => to.to_owned(),
    };
    let path = path.to_str().ok_or_else(|| unsafe_destination(name))?;
    if path.contains(['\r', '\n']) {
        return Err(unsafe_destination(name));
    }
    Ok(path.replace(std::path::MAIN_SEPARATOR, "/"))
}

impl GitService {
    pub(super) fn initialize_recorded_submodule(
        &self,
        repo: &Repository,
        module: &mut Submodule<'_>,
        name: &str,
    ) -> Result<()> {
        let pin = module.index_id().ok_or_else(|| unsafe_destination(name))?;
        let root = repo.workdir().ok_or_else(|| unsafe_destination(name))?;
        let path = module.path().to_owned();
        let metadata = Path::new("modules").join(&path);
        let work = destination(root, &path, name, true)?;
        let git_dir = destination(repo.path(), &metadata, name, false)?;
        #[cfg(windows)]
        if crate::git::open_directory::exceeds_git_path_limit(&git_dir) {
            return Err(GitError::Localized(LocalizedMessage::new(
                messages::REPOSITORY_PATH_TOO_LONG,
                &[("detail", &git_dir.to_string_lossy())],
            )));
        }
        let url = resolved_url(repo, module, name)?;

        // 使用全新的绝对路径克隆，保留原生远端默认分支和跟踪配置。只在校验后检出记录版本。
        // Windows 上临时的 _xxx/.git 不能比最短的 modules/x 更长，否则最终路径合法也会失败。
        #[cfg(windows)]
        let staging = tempfile::Builder::new()
            .prefix("_")
            .rand_bytes(3)
            .tempdir_in(repo.path())?;
        #[cfg(not(windows))]
        let staging = tempfile::tempdir_in(repo.path())?;
        let mut checkout = CheckoutBuilder::new();
        checkout.dry_run();
        let staged = self.clone_to_staging(Some(repo), &url, staging.path(), checkout)?;
        if staged.object_format() != repo.object_format() {
            return Err(mismatch(name));
        }
        staged.find_commit(pin)?;
        staged.set_head_detached(pin)?;
        // 嵌套子模块的元数据仍在最外层 .git/modules 下，当前父模块的工作树不包含它。
        // 两个方向都以包含这份元数据的工作树为基准，独立 gitdir 仍保留绝对路径。
        let link_root = root.ancestors()
            .find(|dir| git_dir.starts_with(dir.join(".git")))
            .unwrap_or(root);
        let gitlink = link_path(&work, &git_dir, link_root, name)?;
        staged
            .config()?
            .set_str("core.worktree", &link_path(&git_dir, &work, link_root, name)?)?;
        drop(staged);
        if self.is_cancelled() {
            return Err(GitError::Localized(LocalizedMessage::new(
                messages::CLONE_CANCELLED,
                &[],
            )));
        }

        // 获取期间目标目录或记录版本可能变化。只发布到未被占用的位置，不删除已有元数据。
        destination(root, &path, name, true)?;
        destination(repo.path(), &metadata, name, false)?;
        let mut index = repo.index()?;
        index.read(true)?;
        let current = repo.find_submodule(name)?;
        if index.get_path(&path, 0).map(|entry| (entry.mode, entry.id)) != Some((0o160000, pin))
            || current.path() != path
            || resolved_url(repo, &current, name)? != url
        {
            return Err(unsafe_destination(name));
        }
        crate::git::checked_head(repo)?;
        fs::create_dir_all(&work)?;
        fs::create_dir_all(git_dir.parent().ok_or_else(|| unsafe_destination(name))?)?;
        let mut link = tempfile::NamedTempFile::new_in(&work)?;
        writeln!(link, "gitdir: {gitlink}")?;
        // 在发布元数据前获取父仓库配置写锁。失败时临时链接和临时仓库均由各自句柄回收。
        module.init(true)?;
        fs::rename(staging.path().join(".git"), &git_dir)?;
        link.persist_noclobber(work.join(".git"))
            .map_err(|e| e.error)?;
        let subrepo = Self::open_repository(&work)?;
        if subrepo.object_format() != repo.object_format() || subrepo.head()?.target() != Some(pin)
        {
            return Err(unsafe_destination(name));
        }
        let mut checkout = CheckoutBuilder::new();
        checkout.safe();
        worktree_compat::checkout_head_preserving_locked_directories(&subrepo, &mut checkout)
            .map_err(|error| {
                GitError::Localized(LocalizedMessage::new(
                    messages::SUBMODULE_CHECKOUT_FAILED_AFTER_INIT,
                    &[("name", name), ("detail", &error.to_string())],
                ))
            })
    }
}

//! 克隆先在同卷的临时目录完成，目标目录只在最后一次无覆盖移动时出现。
use std::fs;
use std::path::Path;
use std::time::Instant;

use git2::{FetchOptions, build::{CheckoutBuilder, RepoBuilder}};
use super::GitService;
use crate::types::{CloneOptions, GitError, OperationEvent, RepoPath, RepositorySnapshot, Result, domain_ui_resources};
use crate::ui_i18n::LocalizedMessage;

fn destination_exists() -> GitError {
    GitError::Localized(LocalizedMessage::new(domain_ui_resources::CLONE_DESTINATION_EXISTS, &[]))
}

fn check_destination(path: &Path) -> Result<()> {
    if super::open_directory::entry_exists(path)? { return Err(destination_exists()); }
    Ok(())
}

// 发布必须在同一文件系统上原子地拒绝已有目标，不能仅依靠移动前的 exists 检查。
#[cfg(windows)]
fn publish(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    // 不传 MOVEFILE_REPLACE_EXISTING。路径已经过文件系统校验，两组 UTF-16 缓冲区在调用期间有效。
    if unsafe { MoveFileExW(wide(from).as_ptr(), wide(to).as_ptr(), 0) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// 普通 rename 会替换竞争者创建的空目录，缺少互斥移动时不执行覆盖。
#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn publish(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn publish(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let result = unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

impl GitService {
    fn check_clone_cancelled(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(GitError::Localized(LocalizedMessage::new(domain_ui_resources::CLONE_CANCELLED, &[])));
        }
        Ok(())
    }

    pub(super) fn clone_to_staging<'a>(
        &'a self,
        parent: Option<&'a git2::Repository>,
        url: &str,
        staging: &Path,
        checkout: CheckoutBuilder<'a>,
    ) -> Result<git2::Repository> {
        // 用同一份 libgit2 展开全局 insteadOf。保留原始地址交给 clone，避免二次展开或改写 origin。
        let source = git2::Remote::create_detached(url)?;
        let expected = source.url()?;
        let mut fetch = FetchOptions::new();
        fetch.remote_callbacks(self.remote_callbacks_for_url(parent, Some(expected)));
        self.apply_fetch_proxy(&mut fetch, Some(expected))?;
        let mut source_error = None;
        let result = RepoBuilder::new()
            .fetch_options(fetch)
            .with_checkout(checkout)
            .remote_create(|repo, name, url| {
                let remote = repo.remote(name, url)?;
                let actual = remote.url()?;
                // 相对本地路径由 clone 转成绝对路径。若条件配置改变了网络地址，旧代理和主机校验不能沿用。
                let check = super::submodule::local_source(actual).and_then(|local| {
                    if local.is_none() && actual != expected {
                        return Err(GitError::Localized(LocalizedMessage::new(domain_ui_resources::CLONE_SOURCE_CHANGED, &[])));
                    }
                    Ok(())
                });
                if let Err(error) = check {
                    let native = git2::Error::from_str(&error.to_string());
                    source_error = Some(error);
                    return Err(native);
                }
                Ok(remote)
            })
            .clone(url, staging);
        result.map_err(|error| source_error.unwrap_or_else(|| error.into()))
    }

    pub fn clone_repo(&self, url: &str, into: &RepoPath) -> Result<RepositorySnapshot> {
        self.clone_repo_with_options(url, into, CloneOptions::default())
    }

    pub fn clone_repo_with_options(
        &self,
        url: &str,
        into: &RepoPath,
        options: CloneOptions,
    ) -> Result<RepositorySnapshot> {
        self.check_clone_cancelled()?;
        let target = std::path::absolute(&into.0)?;
        check_destination(&target)?;
        let parent = target.parent().ok_or_else(destination_exists)?;
        fs::create_dir_all(parent)?;
        let name = target.file_name().ok_or_else(destination_exists)?;
        let destination = fs::canonicalize(parent)?.join(name);
        #[cfg(windows)]
        super::open_directory::validate_init_path(&destination)?;
        // 短目标名贴近 Windows 上限时，不能让临时目录本身耗尽最后的路径空间。
        let mut builder = tempfile::Builder::new();
        #[cfg(windows)]
        {
            let prefix = if name.to_string_lossy().starts_with('_') { "~" } else { "_" };
            let mut random = 5;
            while random > 0 && super::open_directory::exceeds_git_path_limit(
                &destination.with_file_name("x".repeat(random + 1)).join(".git"),
            ) {
                random -= 1;
            }
            builder.prefix(prefix).rand_bytes(random);
        }
        #[cfg(not(windows))]
        builder.prefix("_");
        let staging = builder.tempdir_in(parent)?;
        // 原生克隆在失败时也会按路径清理。Windows 下持有不共享删除的句柄，防止传输途中目录被替换。
        #[cfg(windows)]
        let guard = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE};
            fs::File::options().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(staging.path())?
        };
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::CLONING, &[("url", &format!("{}", url))])));

        self.check_clone_cancelled()?;
        let mut checkout = CheckoutBuilder::new();
        let checkout_progress = self.progress.clone();
        // 检出按文件回调，大仓库可达数十万次；节流上报避免淹没 UI 事件队列。
        let mut last_checkout_emit = Instant::now();
        checkout.progress(move |path, current, total| {
            if let Some(path) = path {
                tracing::debug!("checkout {current}/{total}: {}", path.display());
            }
            if current == total || last_checkout_emit.elapsed() >= std::time::Duration::from_millis(100) {
                last_checkout_emit = Instant::now();
                checkout_progress.emit(OperationEvent::Progress(crate::ui_i18n::format(
                    domain_ui_resources::CHECKING_OUT_OBJECTS,
                    &[("done", &current.to_string()), ("total", &total.to_string())],
                )));
            }
        });

        let repo = self.clone_to_staging(None, url, staging.path(), checkout)?;

        // 取消可能在检出阶段才到达（检出回调无法中止 libgit2）；
        // 进入子模块递归前再检查一次，避免取消后继续拉取子模块。
        self.check_clone_cancelled()?;
        let format = repo.object_format();
        drop(repo);
        let mut repo = Self::open_worktree(staging.path())?;
        if repo.object_format() != format {
            return Err(super::object_id::inconsistent_format());
        }
        if options.recursive_submodules {
            self.update_submodules_for_destination(&repo, Some(&destination.join(".git")))?;
        }

        self.snapshot(&mut repo)?;
        let identity = super::open_directory::git_dir_id(&repo)?;
        drop(repo);
        check_destination(&target)?;
        self.check_clone_cancelled()?;
        #[cfg(windows)]
        drop(guard);
        publish(staging.path(), &target).map_err(|error| {
            if error.kind() == std::io::ErrorKind::AlreadyExists { destination_exists() } else { error.into() }
        })?;
        let _ = staging.keep();
        // 发布后只验证，不再按路径递归删除。迟到的取消只阻止 UI 自动打开。
        let mut repo = Self::open_worktree(&target)?;
        if repo.object_format() != format || super::open_directory::git_dir_id(&repo)? != identity {
            return Err(super::object_id::inconsistent_format());
        }
        let snapshot = self.snapshot(&mut repo)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::CLONED, &[("url", &format!("{}", url))])));
        Ok(snapshot)
    }
}

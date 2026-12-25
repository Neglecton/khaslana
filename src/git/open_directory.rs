use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use git2::{ErrorCode, Repository, RepositoryInitOptions};

use super::GitService;
use crate::types::{GitError, Result, domain_ui_resources as messages};
use crate::ui_i18n::{LocalizedMessage, UiMessage};

#[derive(Debug)]
pub enum DirectoryTarget {
    Repository(PathBuf),
    NeedsInit(InitDirectory),
}

/// 确认期间保留原目录句柄，避免目录删除后文件标识被复用。
#[derive(Debug)]
pub struct InitDirectory {
    path: PathBuf,
    directory: File,
}

impl InitDirectory {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl GitService {
    pub fn inspect_directory(path: &Path) -> Result<DirectoryTarget> {
        let path = std::path::absolute(path)?;
        let directory = open_directory(&path)?;
        if let Some(workdir) = find_workdir(&fs::canonicalize(&path)?)? {
            return Ok(DirectoryTarget::Repository(workdir));
        }
        Ok(DirectoryTarget::NeedsInit(InitDirectory {
            path,
            directory,
        }))
    }

    pub fn init_directory(target: &InitDirectory) -> Result<PathBuf> {
        Self::init_directory_with_format(target, git2::ObjectFormat::Sha1)
    }

    pub fn init_directory_with_format(
        target: &InitDirectory,
        format: git2::ObjectFormat,
    ) -> Result<PathBuf> {
        // 重新解析原入口，既能发现链接改指，也能发现路径未变的目录替换。
        let path = fs::canonicalize(target.path())?;
        let workdir_found = find_workdir(&path)?;
        // 向上探测可能涉及网络盘，放在最后一次身份核对之前，缩短核对与写入的间隔。
        let current = open_directory(&path)?;
        if directory_id(&current)? != directory_id(&target.directory)? {
            return Err(path_error(messages::INIT_DIRECTORY_CHANGED, target.path()));
        }
        if let Some(workdir) = workdir_found {
            return Ok(workdir);
        }

        // 仅允许 libgit2 创建 .git，不补建已经消失的工作目录或其父目录。
        let mut options = RepositoryInitOptions::new();
        options
            .object_format(format)
            .no_reinit(true)
            .mkdir(false)
            .mkpath(false)
            .external_template(false);
        workdir(&Repository::init_opts(&path, &options)?)
    }
}

impl GitService {
    /// 直接打开仓库的统一入口。discover_path 仅查找目录和解析 gitfile，不加载对象格式。
    pub fn open_repository(path: impl AsRef<Path>) -> Result<Repository> {
        let path = path.as_ref();
        let git_dir = Repository::discover_path(path, path.parent()).map_err(open_error)?;
        let expected = super::open_config::preflight(&git_dir)?;
        let repo = Repository::open(path).map_err(open_error)?;
        if repo.object_format() != expected {
            return Err(super::object_id::inconsistent_format());
        }
        Ok(repo)
    }

    pub(crate) fn open_bare_repository(path: &Path) -> Result<Repository> {
        let git_dir = super::open_config::metadata_dir(path)?;
        let expected = super::open_config::preflight(&git_dir)?;
        let repo = Repository::open_bare(path)?;
        if repo.object_format() != expected {
            return Err(super::object_id::inconsistent_format());
        }
        Ok(repo)
    }

    /// 主动打开和会话恢复须在记录最近仓库、建立标签和排队前验证工作树与 HEAD。
    pub fn open_worktree(path: &Path) -> Result<Repository> {
        let repo = Self::open_repository(path)?;
        checked_workdir(&repo)?;
        Ok(repo)
    }
}

fn open_error(error: git2::Error) -> GitError {
    // gitfile 或 commondir 指向的实际目录可能远长于入口。1.9.8 在 discover 阶段就会
    // 校验两者，且没有专用错误码，只匹配 fs_path.c 路径长度检查的原生诊断。
    #[cfg(windows)]
    if error.class() == git2::ErrorClass::Filesystem
        && error.code() == ErrorCode::GenericError
        && error.message().starts_with("path too long: '")
        && error.message().ends_with('\'')
    {
        return GitError::Localized(LocalizedMessage::new(
            messages::REPOSITORY_PATH_TOO_LONG,
            &[("detail", &error.to_string())],
        ));
    }
    error.into()
}

fn find_workdir(path: &Path) -> Result<Option<PathBuf>> {
    // discover 可能越过无效的 .git 找到外层仓库。逐层打开，遇到损坏的标记就停止。
    for dir in path.ancestors() {
        match GitService::open_repository(dir) {
            Ok(repo) => return workdir(&repo).map(Some),
            Err(GitError::Git(error))
                if error.code() == ErrorCode::NotFound
                    && error.class() == git2::ErrorClass::Repository => {}
            Err(error) => return Err(error),
        }
        // 裸仓库缺失 HEAD、objects 或 refs 时，libgit2 也可能只报告未找到仓库。
        let exists = |name: &str| entry_exists(&dir.join(name));
        if exists(".git")?
            || (exists("HEAD")? && (exists("objects")? || exists("refs")?))
            || (exists("config")? && exists("objects")? && exists("refs")?)
        {
            return Err(path_error(messages::DIRECTORY_GIT_METADATA_INVALID, dir));
        }
    }
    // 只有找不到所属仓库时，才需要为新仓库的 .git 校验长度。
    #[cfg(windows)]
    validate_init_path(path)?;
    Ok(None)
}

#[cfg(windows)]
pub(super) fn exceeds_git_path_limit(git_dir: &Path) -> bool {
    // libgit2 在读取对象格式前按最大 OID 宽度检查 pack 锁路径，SHA-1 仓库也同样受限。
    // 初始化时库会先写模板再重开，因此需要提前检查最终元数据目录，包括子模块的独立 git_dir。
    let native = git_dir.to_string_lossy();
    let length = if let Some(unc) = native.strip_prefix(r"\\?\UNC\") {
        2 + unc.chars().count()
    } else {
        native.strip_prefix(r"\\?\").unwrap_or(&native).chars().count()
    };
    let suffix = "/objects/pack/pack-.pack.lock".len() + libgit2_sys::GIT_OID_MAX_HEXSIZE;
    length + suffix > windows_sys::Win32::Foundation::MAX_PATH as usize
}

#[cfg(windows)]
pub(super) fn validate_init_path(path: &Path) -> Result<()> {
    if exceeds_git_path_limit(&path.join(".git")) {
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::INIT_DIRECTORY_TOO_LONG,
            &[],
        )));
    }
    Ok(())
}

pub(super) fn entry_exists(path: &Path) -> io::Result<bool> {
    // 悬空的 .git 符号链接也占用该路径，权限错误必须原样上报。
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn checked_workdir(repo: &Repository) -> Result<&Path> {
    let path = repo.workdir().ok_or_else(|| {
        GitError::Localized(LocalizedMessage::new(
            messages::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE,
            &[],
        ))
    })?;
    super::checked_head(repo)?;
    Ok(path)
}

fn workdir(repo: &Repository) -> Result<PathBuf> {
    let path = checked_workdir(repo)?;
    // libgit2 使用正斜杠且带末尾分隔符。和目录选择器统一，避免最近记录按不同字符串重复入库。
    Ok(path.components().collect())
}

fn path_error(message: UiMessage, path: &Path) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        message,
        &[("path", &path.to_string_lossy())],
    ))
}

#[cfg(unix)]
pub(super) type DirectoryId = (u64, u64);
#[cfg(windows)]
pub(super) type DirectoryId = (u64, [u8; 16]);

pub(super) fn git_dir_id(repo: &Repository) -> Result<DirectoryId> {
    Ok(directory_id(&open_directory(repo.path())?)?)
}

fn open_directory(path: &Path) -> Result<File> {
    if !fs::metadata(path)?.is_dir() {
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::THIS_PATH_IS_NOT_A_DIRECTORY,
            &[],
        )));
    }
    let mut options = File::options();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_DIRECTORY);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        &mut options,
        windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
    );
    Ok(options.read(true).open(path)?)
}

#[cfg(unix)]
fn directory_id(directory: &File) -> io::Result<DirectoryId> {
    use std::os::unix::fs::MetadataExt;

    let metadata = directory.metadata()?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(windows)]
fn directory_id(directory: &File) -> io::Result<DirectoryId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut info = FILE_ID_INFO::default();
    // 句柄由 File 持有，输出缓冲区类型和大小均与 FileIdInfo 对应。
    let ok = unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle(),
            FileIdInfo,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

#[cfg(test)]
#[path = "../tests/git/open_directory.rs"]
mod tests;

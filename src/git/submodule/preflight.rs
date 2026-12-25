//! libgit2 1.9.8 在状态、差异及本地传输内直接打开仓库。无值 objectformat 会令
//! 原生层解引用空指针，必须在进入这些接口前使用与直接打开仓库相同的配置校验。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use git2::Repository;

use crate::git::{GitService, ensure_worktree_relative_path, object_id::inconsistent_format};
use crate::types::{Result, domain_ui_resources as messages};

// 子模块业务要求解析声明成功。没有 gitlink 的普通工作树允许用户编辑、暂存 .gitmodules 草稿。
pub(super) fn checked_modules(repo: &Repository) -> Result<Vec<git2::Submodule<'_>>> {
    let modules = repo.submodules()?;
    check_children(repo, &modules, &mut HashSet::new(), false)?;
    Ok(modules)
}

pub(in crate::git) fn preflight(repo: &Repository) -> Result<()> {
    check_worktree(repo, &mut HashSet::new(), false).map(drop)
}

pub(in crate::git) fn check_index(repo: &Repository) -> Result<()> {
    check_worktree(repo, &mut HashSet::new(), true).map(drop)
}

fn gitlink_path(bytes: &[u8]) -> Result<&Path> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Ok(Path::new(std::ffi::OsStr::from_bytes(bytes)))
    }
    #[cfg(not(unix))]
    Ok(Path::new(
        std::str::from_utf8(bytes).map_err(|_| inconsistent_format())?,
    ))
}

// 仅声明文件冲突且有 gitlink 时返回已检查的索引，供状态读取绕开不可解析的声明。
fn check_worktree(
    repo: &Repository,
    seen: &mut HashSet<PathBuf>,
    check_links: bool,
) -> Result<Option<git2::Index>> {
    // foreach 合并 .gitmodules、索引和 HEAD，仅探测 .git 是否存在。即使工作区删除了
    // .gitmodules，索引里的 gitlink 仍可触发原生 status 和 workdir_id 打开子仓库。
    let modules = match repo.submodules() {
        Ok(modules) => modules,
        Err(err)
            if matches!(
                err.class(),
                git2::ErrorClass::Config | git2::ErrorClass::Submodule
            ) =>
        {
            let manifest = Path::new(".gitmodules");
            if !repo
                .workdir()
                .is_some_and(|root| root.join(manifest).is_file())
            {
                return Err(err.into());
            }
            let index = repo.index()?;
            let conflicted = (1..=3).any(|stage| index.get_path(manifest, stage).is_some());
            // 冲突标记使声明无法解析。用索引各阶段的实际 gitlink 路径检查子仓库，
            // 让冲突快照、中止和跳过仍可用；普通草稿仅在没有 gitlink 时放行。
            let mut checked = HashSet::new();
            for entry in index.iter().filter(|entry| entry.mode == 0o160000) {
                if !conflicted {
                    return Err(err.into());
                }
                if checked.contains(&entry.path) {
                    continue;
                }
                check_child(repo, gitlink_path(&entry.path)?, seen, check_links)?;
                checked.insert(entry.path);
            }
            return Ok((!checked.is_empty()).then_some(index));
        }
        Err(err) => return Err(err.into()),
    };
    check_children(repo, &modules, seen, check_links)?;
    Ok(None)
}

pub(in crate::git) fn for_each_status(
    repo: &Repository,
    options: &mut git2::StatusOptions,
    mut record: impl FnMut(&[u8], git2::Status),
) -> Result<()> {
    if let Some(index) = check_worktree(repo, &mut HashSet::new(), false)? {
        // 原生工作区差异会再读含冲突标记的 .gitmodules。保留完整暂存状态，单独比较
        // 已检查过的子仓库 HEAD 和工作区，再让原生接口处理其余工作区文件。
        options.show(git2::StatusShow::Index);
        for entry in repo.statuses(Some(options))?.iter() {
            record(entry.path_bytes(), entry.status());
        }
        for entry in index.iter().filter(|entry| entry.mode == 0o160000) {
            let path = gitlink_path(&entry.path)?;
            // 冲突中的 gitlink 已由索引报告，只有阶段 0 能作为工作区的比较基准。
            if index.get_path(path, 0).is_none() {
                continue;
            }
            if let Some(child) = child_repository(repo, path, false)? {
                if child.head()?.target() != Some(entry.id) || child_has_changes(&child)? {
                    record(&entry.path, git2::Status::WT_MODIFIED);
                }
            } else if let Some(root) = repo.workdir()
                && !root.join(path).try_exists()?
            {
                record(&entry.path, git2::Status::WT_DELETED);
            }
        }
        options
            .show(git2::StatusShow::Workdir)
            .exclude_submodules(true);
    }
    for entry in repo.statuses(Some(options))?.iter() {
        record(entry.path_bytes(), entry.status());
    }
    Ok(())
}

fn child_has_changes(repo: &Repository) -> Result<bool> {
    // statuses(None) 默认包含忽略文件；同时保留嵌套子仓库自身声明冲突时的恢复路径。
    let mut options = git2::StatusOptions::new();
    options
        .include_untracked(true)
        .include_ignored(false)
        .recurse_untracked_dirs(true);
    let mut dirty = false;
    for_each_status(repo, &mut options, |_, _| dirty = true)?;
    Ok(dirty)
}

fn check_children(
    repo: &Repository,
    modules: &[git2::Submodule<'_>],
    seen: &mut HashSet<PathBuf>,
    check_links: bool,
) -> Result<()> {
    for module in modules {
        check_child(
            repo,
            module.path(),
            seen,
            check_links && module.index_id().is_some(),
        )?;
    }
    Ok(())
}

fn check_child(
    repo: &Repository,
    path: &Path,
    seen: &mut HashSet<PathBuf>,
    check_link: bool,
) -> Result<()> {
    let Some(child) = child_repository(repo, path, check_link)? else {
        return Ok(());
    };
    // 原生脏检查会递归进入嵌套子模块。拒绝 gitfile 构成的环，避免无限递归。
    let identity = child.path().canonicalize()?;
    if !seen.insert(identity.clone()) {
        return Err(inconsistent_format());
    }
    check_worktree(&child, seen, false)?;
    seen.remove(&identity);
    Ok(())
}

fn child_repository(
    repo: &Repository,
    path: &Path,
    check_link: bool,
) -> Result<Option<Repository>> {
    let Some(root) = repo.workdir() else {
        return Ok(None);
    };
    ensure_worktree_relative_path(
        path,
        crate::ui_i18n::text(messages::SYNCHRONIZING_RECORDED_SUBMODULE_REVISIONS),
    )?;
    let work = root.join(path);
    if !work.is_dir() || !work.join(".git").try_exists()? {
        return Ok(None);
    }
    let child = GitService::open_repository(work)?;
    if check_link && child.object_format() != repo.object_format() {
        return Err(super::initial::mismatch(&path.to_string_lossy()));
    }
    Ok(Some(child))
}

// git_index_add_bypath 也会把没有登记在 .gitmodules 中的仓库作为 gitlink 写入。
// 先按 add_all 的原生路径匹配规则只收集目录，返回正值使本次遍历不修改索引或对象库。
pub(in crate::git) fn check_stage_paths(
    repo: &Repository,
    index: &mut git2::Index,
    paths: &[&Path],
) -> Result<HashSet<PathBuf>> {
    let mut nested = HashSet::new();
    if paths.contains(&Path::new(".")) {
        check_index(repo)?;
    } else {
        preflight(repo)?;
    }
    for &path in paths {
        if path == Path::new(".") {
            index.add_all(
                ["*"],
                git2::IndexAddOption::DEFAULT,
                Some(&mut |path: &Path, _| {
                    if path.as_os_str().as_encoded_bytes().ends_with(b"/") {
                        nested.insert(path.components().as_path().to_owned());
                    }
                    1
                }),
            )?;
        } else {
            child_repository(repo, path, true)?;
        }
    }
    for path in &nested {
        child_repository(repo, path, true)?;
    }
    Ok(nested)
}

pub(in crate::git) fn local_source(url: &str) -> Result<Option<git2::ObjectFormat>> {
    // 与 git_fs_path_from_url_or_path 相同，仅解码 file:/// 与 file://localhost/。
    // 不能将普通路径中的百分号、加号、井号解释为 URL 语法。
    if let Some(path) = url
        .strip_prefix("file://localhost")
        .or_else(|| url.strip_prefix("file://"))
        .filter(|path| path.starts_with('/') && !path.starts_with("//"))
    {
        #[cfg(windows)]
        let path = &path[1..];
        let decoded = percent_encoding::percent_decode_str(path);
        #[cfg(unix)]
        let source = {
            use std::os::unix::ffi::OsStringExt;
            PathBuf::from(std::ffi::OsString::from_vec(decoded.collect()))
        };
        #[cfg(not(unix))]
        let source = PathBuf::from(
            decoded
                .decode_utf8()
                .map_err(|_| inconsistent_format())?
                .as_ref(),
        );
        Ok(Some(GitService::open_repository(source)?.object_format()))
    } else if !url.contains("://") && Path::new(url).is_dir() {
        Ok(Some(GitService::open_repository(url)?.object_format()))
    } else {
        Ok(None)
    }
}

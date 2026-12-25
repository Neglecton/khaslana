//! libgit2 1.9.8 的 load_objectformat 会把无值配置交给 strcmp，不能等到原生打开返回后
//! 才检查。先通过只定位目录的接口和配置解析器检查，再核对实际打开的仓库格式。

use std::ffi::{CStr, CString, c_char, c_int, c_uint};
use std::fs;
use std::path::{Path, PathBuf};

use git2::{Binding, Config, ConfigEntry, ObjectFormat, Repository};

use super::object_id::{FormatDeclaration, inconsistent_format};
use crate::types::Result;

// 锁定的 vendored 1.9.8：include/git2/config.h 和 src/util/wildmatch.h。
// 后者是库内符号，升级时须和 config_file.c 的条件匹配规则一起核对。路径规则不能
// 改用 Pathspec，它对目录前缀、否定模式和斜杠有不同的匹配语义。
unsafe extern "C" {
    fn git_config_parse_path(out: <git2::Buf as Binding>::Raw, value: *const c_char) -> c_int;
    fn wildmatch(pattern: *const c_char, text: *const c_char, flags: c_uint) -> c_int;
}

// libgit2 的配置解析器按最后一个正斜杠找包含文件的父目录，Windows 的 Path::join
// 可能混入反斜杠，导致嵌套 include 指向错误的目录。
fn config_file(path: &Path) -> Result<Config> {
    #[cfg(windows)]
    let normalized = path
        .to_str()
        .ok_or_else(inconsistent_format)?
        .replace(std::path::MAIN_SEPARATOR, "/");
    #[cfg(windows)]
    let path = Path::new(&normalized);
    Ok(Config::open(path)?)
}

fn expand_home(value: &str) -> Result<String> {
    let value = CString::new(value).map_err(|_| inconsistent_format())?;
    let buf = git2::Buf::new();
    // 使用 git2 自己管理的缓冲区，保持与包含文件解析器相同的 HOME 展开方式。
    let code = unsafe { git_config_parse_path(buf.raw(), value.as_ptr()) };
    if code < 0 {
        return Err(git2::Error::last_error(code).into());
    }
    Ok(buf.as_str()?.to_owned())
}

fn origin_directory(entry: &ConfigEntry<'_>) -> Result<String> {
    // 配置迭代器持有条目，origin_path 在下一次 next 之前有效。相对路径按条目来源解析。
    let origin = unsafe { (*entry.raw()).origin_path };
    if origin.is_null() {
        return Err(inconsistent_format());
    }
    let path = unsafe { CStr::from_ptr(origin) }
        .to_str()
        .map_err(|_| inconsistent_format())?;
    // git_fs_path_dirname_r 即使在 Windows 下也只按正斜杠截取，不把配置里的反斜杠转为目录分隔符。
    Ok(match path.rfind('/') {
        Some(end) => path[..=end].to_owned(),
        None => "./".to_owned(),
    })
}

fn include_path(origin: &str, value: &str) -> Result<PathBuf> {
    if value.starts_with("~/") {
        Ok(PathBuf::from(expand_home(value)?))
    } else if Path::new(value).has_root() {
        Ok(PathBuf::from(value))
    } else {
        Ok(PathBuf::from(format!("{origin}{value}")))
    }
}

fn gitdir_pattern(origin: &str, pattern: &str) -> Result<String> {
    // 复用 wildmatch 时必须保留模式中的转义，不能将整个模式按 Windows 路径规范化。
    if pattern.starts_with("./") || (cfg!(windows) && pattern.starts_with(".\\")) {
        return Ok(format!("{origin}{}", pattern[2..].trim_start_matches('/')));
    }
    if pattern.starts_with("~/") || (cfg!(windows) && pattern.starts_with("~\\")) {
        return expand_home(&format!("~/{}", &pattern[1..]));
    }
    // Windows 的 git_fs_path_is_absolute 只把带盘符的绝对路径视为完整模式。
    let absolute = Path::new(pattern).is_absolute()
        && (!cfg!(windows) || pattern.as_bytes().get(1) == Some(&b':'));
    if absolute {
        Ok(pattern.to_owned())
    } else {
        Ok(format!("**/{}", pattern.trim_start_matches('/')))
    }
}

// 游离后所有 onbranch 条件都失效，不能用当前磁盘上的 HEAD 代替目标状态。
#[derive(Clone, Copy, Default)]
enum HeadContext<'a> {
    #[default]
    Current,
    Branch(&'a str),
    Detached,
}

fn condition_matches(
    git_dir: &Path,
    origin: &str,
    condition: &str,
    head: HeadContext<'_>,
) -> Result<bool> {
    const WM_PATHNAME: c_uint = 2;
    const WM_CASEFOLD: c_uint = 1;
    let mut flags = WM_PATHNAME;
    let (mut pattern, text) = if let Some(branch) = condition.strip_prefix("onbranch:") {
        let current;
        let name = match head {
            HeadContext::Detached => return Ok(false),
            HeadContext::Branch(target) => target.as_bytes(),
            HeadContext::Current => {
                current = fs::read(git_dir.join("HEAD"))?;
                let Some(name) = current.trim_ascii_end().strip_prefix(b"ref: refs/heads/") else {
                    return Ok(false);
                };
                name
            }
        };
        (branch.to_owned(), name.to_owned())
    } else {
        let pattern = if let Some(path) = condition.strip_prefix("gitdir/i:") {
            flags |= WM_CASEFOLD;
            path
        } else if let Some(path) = condition.strip_prefix("gitdir:") {
            path
        } else {
            return Ok(false);
        };
        let pattern = gitdir_pattern(origin, pattern)?;
        let text = git_dir
            .to_str()
            .ok_or_else(inconsistent_format)?
            .replace(std::path::MAIN_SEPARATOR, "/");
        (pattern, text.trim_end_matches('/').as_bytes().to_vec())
    };
    if condition.ends_with(std::path::is_separator) {
        pattern.push_str("**");
    }
    let pattern = CString::new(pattern).map_err(|_| inconsistent_format())?;
    let text = CString::new(text).map_err(|_| inconsistent_format())?;
    // 与 config_file.c 的条件匹配共用相同实现。两个 C 字符串都活到调用返回。
    Ok(unsafe { wildmatch(pattern.as_ptr(), text.as_ptr(), flags) } == 0)
}

#[derive(Default)]
struct Configuration<'a> {
    main: FormatDeclaration,
    expanded: FormatDeclaration,
    worktree_config: bool,
    head: HeadContext<'a>,
}

impl Configuration<'_> {
    fn check(&mut self, git_dir: &Path, config: &Config, depth: u32, primary: bool) -> Result<()> {
        let mut entries = config.entries(None)?;
        while let Some(entry) = entries.next() {
            let entry = entry?;
            let level = depth + entry.include_depth();
            self.expanded.update(entry)?;
            if primary && level == 0 {
                self.main.update(entry)?;
            }
            let key = entry.name_bytes();
            if key == b"extensions.worktreeconfig" {
                self.worktree_config = !entry.has_value() || Config::parse_bool(entry.value()?)?;
            }
            // 独立 Config 解析器已经展开普通 include，但没有仓库上下文，会跳过 includeIf。
            // includeIf.path 没有条件子节，前后缀共享同一个点，原生库会忽略它。
            if entry.has_value()
                && let Some(condition) = key
                    .strip_prefix(b"includeif.")
                    .and_then(|key| key.strip_suffix(b".path"))
            {
                let condition =
                    std::str::from_utf8(condition).map_err(|_| inconsistent_format())?;
                let origin = origin_directory(entry)?;
                if !condition_matches(git_dir, &origin, condition, self.head)? {
                    continue;
                }
                // 与锁定库 config_file.c 的 MAX_INCLUDE_DEPTH 一致，限制条件引用环。
                if level >= 10 {
                    return Err(inconsistent_format());
                }
                let path = include_path(&origin, entry.value()?)?;
                if path.try_exists()? {
                    self.check(git_dir, &Config::open(&path)?, level + 1, false)?;
                }
            }
        }
        Ok(())
    }
}

/// 裸仓库和关联工作树的公共目录都必须使用 libgit2 规范化后的路径，否则 `.` 和 `..`
/// 会让 gitdir 条件失配。额外核对目录身份，防止意外上溯或命中内部的另一个 .git。
pub(super) fn metadata_dir(path: &Path) -> Result<PathBuf> {
    let found = git2::Repository::discover_path(path, path.parent())?;
    if fs::canonicalize(&found)? != fs::canonicalize(path)? {
        return Err(inconsistent_format());
    }
    Ok(found)
}

pub(super) fn preflight(git_dir: &Path) -> Result<ObjectFormat> {
    preflight_for_head(git_dir, HeadContext::Current)
}

pub(super) fn check_target_branch(repo: &Repository, target: &str) -> Result<()> {
    check_target(repo, HeadContext::Branch(target))
}

pub(super) fn check_detached(repo: &Repository) -> Result<()> {
    check_target(repo, HeadContext::Detached)
}

// onbranch 读取 HEAD 直接写下的名称。快进和变基则会将已解析的分支名写回 HEAD，
// 两者在 HEAD → 本地分支别名 → 本地分支时不同。
pub(super) fn check_resolved_branch(repo: &Repository, head: &git2::Reference<'_>) -> Result<()> {
    if head.is_branch() {
        check_target_branch(repo, head.shorthand()?)?;
    }
    Ok(())
}

// 不能先切换 HEAD 再验证：onbranch 可能令下一次打开使用另一套对象格式。
fn check_target(repo: &Repository, head: HeadContext<'_>) -> Result<()> {
    if preflight_for_head(repo.path(), head)? != repo.object_format() {
        return Err(inconsistent_format());
    }
    Ok(())
}

// libgit2 在切换 HEAD、删除和重命名分支时会重新打开其他工作树。
fn for_each_worktree(repo: &Repository, check: impl Fn(&Path) -> Result<()>) -> Result<()> {
    check(repo.commondir())?;
    let linked = repo.commondir().join("worktrees");
    if linked.try_exists()? {
        for name in &repo.worktrees()? {
            check(&linked.join(name?.ok_or_else(inconsistent_format)?))?;
        }
    }
    Ok(())
}

pub(super) fn check_other_worktrees(repo: &Repository) -> Result<()> {
    for_each_worktree(repo, |git_dir| {
        if git_dir != repo.path() && preflight(git_dir)? != repo.object_format() {
            return Err(inconsistent_format());
        }
        Ok(())
    })
}

pub(super) fn check_rename(repo: &Repository, old_ref: &str, target: &str) -> Result<()> {
    use crate::types::{GitError, domain_ui_resources};
    use crate::ui_i18n::LocalizedMessage;

    for_each_worktree(repo, |git_dir| {
        let head = fs::read(git_dir.join("HEAD"))?;
        let Some(name) = head.trim_ascii_end().strip_prefix(b"ref: ") else {
            return Ok(());
        };
        let invalid = || GitError::Localized(LocalizedMessage::new(
            domain_ui_resources::INVALID_HEAD_REFERENCE, &[],
        ));
        let mut name = std::str::from_utf8(name).map_err(|_| invalid())?.to_owned();
        // 普通本地分支引用由全部工作树共享。原生 rename 只会改写直接指向旧名的 HEAD。
        for depth in 0..=10 {
            if !name.starts_with("refs/heads/") || !git2::Reference::is_valid_name(&name) {
                return Err(invalid());
            }
            if name == old_ref {
                if depth != 0 {
                    return Err(GitError::Localized(LocalizedMessage::new(
                        domain_ui_resources::INDIRECT_BRANCH_RENAME, &[("branch", old_ref)],
                    )));
                }
                if preflight_for_head(git_dir, HeadContext::Branch(target))? != repo.object_format() {
                    return Err(inconsistent_format());
                }
                return Ok(());
            }
            let reference = match repo.find_reference(&name) {
                Err(e) if depth == 0 && e.code() == git2::ErrorCode::NotFound => return Ok(()),
                result => result?,
            };
            let Some(next) = reference.symbolic_target()? else { return Ok(()) };
            name = next.to_owned();
        }
        Err(invalid())
    })
}

/// discover_path 已解析 gitfile，linked worktree 仍要按 commondir 定位主配置。
fn preflight_for_head(git_dir: &Path, head: HeadContext<'_>) -> Result<ObjectFormat> {
    let common = git_dir.join("commondir");
    let root = if common.is_file() {
        let value = fs::read_to_string(common)?;
        let value = value.trim_ascii_end();
        // lookup_commondir 只把 ./ 和 ../ 解释为相对 git_dir；不能误读进程工作目录。
        if !Path::new(value).is_absolute() && !value.starts_with("./") && !value.starts_with("../")
        {
            return Err(inconsistent_format());
        }
        metadata_dir(&git_dir.join(value))?
    } else {
        git_dir.to_owned()
    };
    let mut config = Configuration {
        head,
        ..Configuration::default()
    };
    config.check(git_dir, &Config::open_default()?, 0, false)?;
    // 只有本地配置决定是否加载 config.worktree。
    config.worktree_config = false;
    config.check(git_dir, &config_file(&root.join("config"))?, 0, true)?;
    if config.worktree_config {
        config.check(
            git_dir,
            &config_file(&git_dir.join("config.worktree"))?,
            0,
            false,
        )?;
    }
    let expected = config.main.storage_format()?;
    if config.expanded.storage_format()? != expected {
        return Err(inconsistent_format());
    }
    Ok(expected)
}

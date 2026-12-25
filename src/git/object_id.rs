//! 仓库决定对象格式。git2 默认按 SHA-1 解析，且会为短输入补零，不能直接用作完整身份。

use git2::{Commit, ErrorCode, ObjectFormat, Oid, Reference, Repository};

use super::GitService;
use crate::types::{GitError, Result, domain_ui_resources};
use crate::ui_i18n::LocalizedMessage;

pub(crate) fn zero_oid(format: ObjectFormat) -> Oid {
    match format {
        ObjectFormat::Sha1 => Oid::ZERO_SHA1,
        ObjectFormat::Sha256 => Oid::ZERO_SHA256,
    }
}

pub(crate) fn hex_len(format: ObjectFormat) -> usize {
    zero_oid(format).as_bytes().len() * 2
}

fn invalid_id(value: &str) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        domain_ui_resources::INVALID_COMMIT_ID,
        &[("value0", value)],
    ))
}

pub(crate) fn full_oid(format: ObjectFormat, value: &str) -> Result<Oid> {
    if value.len() != hex_len(format) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid_id(value));
    }
    Ok(Oid::from_str_ext(value, format)?)
}

impl GitService {
    pub(crate) fn find_commit_by_oid<'repo>(
        &self,
        repo: &'repo Repository,
        commit_oid: &str,
    ) -> Result<Commit<'repo>> {
        let oid = full_oid(repo.object_format(), commit_oid)?;
        Ok(repo.find_commit(oid)?)
    }

    /// 仅用于明确输入的缩写，返回唯一匹配的完整身份。完整 SHA-1 不作 SHA-256 缩写。
    pub fn resolve_commit_prefix(&self, repo: &Repository, prefix: &str) -> Result<Oid> {
        if prefix.is_empty()
            || prefix.len() >= hex_len(repo.object_format())
            || prefix.len() == hex_len(ObjectFormat::Sha1)
            || !prefix.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(invalid_id(prefix));
        }
        Ok(repo.find_commit_by_prefix(prefix)?.id())
    }
}

pub(super) fn inconsistent_format() -> GitError {
    GitError::Localized(LocalizedMessage::new(
        domain_ui_resources::INCONSISTENT_OBJECT_FORMAT,
        &[],
    ))
}

#[derive(Default)]
pub(super) struct FormatDeclaration {
    version: i32,
    format: Option<ObjectFormat>,
}

impl FormatDeclaration {
    pub(super) fn update(&mut self, entry: &git2::ConfigEntry<'_>) -> Result<()> {
        // Git 逐条解析算法和版本数字。无值条目不能取值，后续合法算法也不能掩盖未知算法。
        let value = || {
            if !entry.has_value() {
                return Err(inconsistent_format());
            }
            Ok(entry.value()?)
        };
        match entry.name_bytes() {
            b"core.repositoryformatversion" => {
                self.version = git2::Config::parse_i32(value()?)?;
            }
            b"extensions.objectformat" => {
                self.format = Some(match value()? {
                    "sha1" => ObjectFormat::Sha1,
                    "sha256" => ObjectFormat::Sha256,
                    _ => return Err(inconsistent_format()),
                });
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn storage_format(&self) -> Result<ObjectFormat> {
        // 版本范围只约束最终生效的数字，较早的版本可以被后续声明覆盖。
        if !matches!(self.version, 0 | 1) {
            return Err(inconsistent_format());
        }
        // libgit2 1.9 会忽略版本 0 的 objectformat，Git 则会拒绝这个仓库。
        if self.version == 0 && self.format.is_some() {
            return Err(inconsistent_format());
        }
        Ok(self.format.unwrap_or(ObjectFormat::Sha1))
    }
}

pub(super) fn check_object_format(repo: &Repository) -> Result<()> {
    // 已打开的句柄可能早于配置变更，写入前按当前分支和工作树重新检查所有生效的声明。
    if super::open_config::preflight(repo.path())? != repo.object_format() {
        return Err(inconsistent_format());
    }
    Ok(())
}

fn invalid_head() -> GitError {
    GitError::Localized(LocalizedMessage::new(
        domain_ui_resources::INVALID_HEAD_REFERENCE,
        &[],
    ))
}

/// 提交到 HEAD 时 libgit2 会更新符号链最终指向的引用。既要校验入口，也要校验
/// 解析后的引用，防止把标签或远端跟踪引用当成本地分支写入。
pub(super) fn checked_head(repo: &Repository) -> Result<Option<(Reference<'_>, Commit<'_>)>> {
    check_object_format(repo)?;
    let head = repo.find_reference("HEAD")?;
    let head = if let Some(name) = head.symbolic_target()? {
        if !name.starts_with("refs/heads/") || !Reference::is_valid_name(name) {
            return Err(invalid_head());
        }
        let branch = match repo.find_reference(name) {
            // 仅允许 HEAD 直接指向尚未出生的本地分支。已有分支的悬空链仍须报错。
            Err(error) if error.code() == ErrorCode::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
            Ok(branch) => branch,
        };
        if branch.symbolic_target_bytes().is_some() {
            let resolved = branch.resolve()?;
            if !resolved.is_branch() {
                return Err(invalid_head());
            }
            resolved
        } else {
            branch
        }
    } else {
        head
    };
    let commit = repo.find_commit(head.target().ok_or_else(invalid_head)?)?;
    Ok(Some((head, commit)))
}

pub(super) fn head_commit(repo: &Repository) -> Result<Option<Commit<'_>>> {
    Ok(checked_head(repo)?.map(|(_, commit)| commit))
}

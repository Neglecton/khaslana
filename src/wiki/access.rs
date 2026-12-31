//! 单次 Wiki 任务的只读授权边界。根目录来自宿主已求交的范围，模型不能修改。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};

use crate::types::{GitError, Result};

mod content;
mod context;
mod document;
mod index;
mod query;
mod structure;

pub(crate) use query::{Planning, dispatch, schemas};

#[derive(Clone, Default)]
pub struct WikiAccessPolicy {
    // None 表示未指定硬范围。非空输入中的非法根全部丢弃后仍然必须拒绝所有路径。
    roots: Option<Arc<Vec<String>>>,
    // 仅在规划执行器的局部副本启用，目录规划额外排除生成文件与第三方目录。
    planning: bool,
    cancelled: Arc<AtomicBool>,
    guard: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    evidence: Arc<Mutex<BTreeSet<(String, u32, u32)>>>,
}

impl WikiAccessPolicy {
    pub fn new(roots: Vec<String>, cancelled: Arc<AtomicBool>) -> Self {
        let roots = (!roots.is_empty()).then(|| {
            let mut valid = roots.into_iter().filter_map(|root| {
                let path = root.replace('\\', "/");
                let path = path.strip_prefix("./").unwrap_or(&path).trim_end_matches('/');
                safe_path(path).then(|| path.to_owned())
            }).collect::<Vec<_>>();
            valid.sort();
            valid.dedup();
            Arc::new(valid)
        });
        Self { roots, cancelled, ..Self::default() }
    }

    pub fn narrowed(&self, roots: &[String]) -> Self {
        let mut child = self.clone();
        let Some(requested) = Self::new(roots.to_vec(), self.cancelled.clone()).roots else {
            return child;
        };
        let mut intersection = requested.iter().filter(|path| self.allows(path)).cloned().collect::<Vec<_>>();
        if let Some(current) = &self.roots {
            intersection.extend(current.iter().filter(|path| requested.iter().any(|root| below(path, root))).cloned());
        }
        intersection.sort();
        intersection.dedup();
        child.roots = Some(Arc::new(intersection));
        child
    }

    pub fn with_guard(mut self, guard: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.guard = Some(guard);
        self
    }

    /// 传输层用同一取消标记唤醒阻塞读写，不向模型或工具公开权限回调。
    pub(crate) fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Acquire) || self.guard.as_ref().is_some_and(|guard| !guard()) {
            self.cancelled.store(true, Ordering::Release);
            return Err(error("cancelled_or_revoked"));
        }
        Ok(())
    }

    pub fn is_restricted(&self) -> bool {
        self.roots.is_some()
    }

    /// None 表示全仓，Some 空切片表示求交后没有任何授权路径。
    pub(crate) fn roots(&self) -> Option<&[String]> {
        self.roots.as_deref().map(Vec::as_slice)
    }

    fn valid_path(&self, path: &str) -> bool {
        if self.planning {
            super::catalog::safe_path(path) && !super::is_vendor_or_generated_path(path)
        } else {
            safe_path(path)
        }
    }

    pub fn allows(&self, path: &str) -> bool {
        if self.planning && path.contains('\\') { return false; }
        let path = path.replace('\\', "/");
        self.valid_path(&path) && self.roots.as_ref().is_none_or(|roots| {
            roots.iter().any(|root| below(&path, root))
        })
    }

    // 只允许沿已授权根的祖先目录向下定位，祖先目录里的兄弟文件没有读取权。
    fn directory(&self, path: &str) -> bool {
        path.is_empty() || self.allows(path) || (self.valid_path(path) && self.roots.as_ref()
            .is_some_and(|roots| roots.iter().any(|root| below(root, path))))
    }

    pub fn record_evidence(&self, path: &str, start: u32, end: u32) {
        if start > 0 && start <= end && self.allows(path) && !self.cancelled.load(Ordering::Acquire)
            && let Ok(mut entries) = self.evidence.lock()
        {
            entries.insert((path.replace('\\', "/"), start, end));
        }
    }

    pub fn evidence(&self) -> Vec<(String, u32, u32)> {
        self.evidence.lock().map(|entries| entries.iter().filter(|(path, _, _)| self.allows(path))
            .cloned().collect()).unwrap_or_default()
    }
}

fn below(path: &str, root: &str) -> bool {
    root.is_empty() || path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn safe_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 4096 { return false; }
    let lower = path.to_ascii_lowercase();
    !path.contains([':', '\\'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| {
            part.is_empty() || part.ends_with(['.', ' ']) || part.starts_with(' ')
                || super::is_sensitive_path(part)
                || matches!(part.to_ascii_lowercase().as_str(),
                    ".git" | ".ssh" | ".aws" | ".gnupg" | ".kube" | ".docker" | "shadow" | "passwd")
        })
        && !["%2e", "%2f", "%5c", "%00", "%25", "%3a"].iter().any(|code| lower.contains(code))
}

// 错误码不回显路径、搜索串、解析器上下文或本机绝对路径。
fn error(code: &'static str) -> GitError {
    GitError::Message(code.to_owned())
}

/// 规划与工具调用复用同一个只读入口，不读取工作区中的说明或未提交的链接目标。
pub fn project_context(repo_path: &Path, commit: &str, policy: &WikiAccessPolicy) -> Result<String> {
    policy.check()?;
    let repo = crate::GitService::open_repository(repo_path).map_err(|_| error("repository_unavailable"))?;
    let view = query::Snapshot::new(&repo, commit, policy, &policy.cancelled)?;
    context::collect(&view, 12_000)
}

#[cfg(test)]
#[path = "../tests/wiki/access.rs"]
mod tests;

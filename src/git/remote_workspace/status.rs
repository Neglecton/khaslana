use std::collections::BTreeMap;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use crate::types::{BranchSyncStatus, ChangeState, RemoteInfo, RepositorySnapshot, WorktreeChange};

use super::refs::{self, Refs};
use super::{Git, RemoteExecutor, Result, domain, error, malformed, messages, oid, records, text};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteSnapshot {
    pub snapshot: RepositorySnapshot,
    pub sync: Option<BranchSyncStatus>,
    pub revision: RemoteRevision,
}

// 不以 XY 状态代替版本。相同的 MM 可以对应完全不同的已暂存 blob 和工作区内容。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRevision {
    root: String,
    directory: String,
    head: Option<String>,
    commit: Option<String>,
    status: [u8; 32],
    index: [u8; 32],
    worktree: [u8; 32],
    config: [u8; 32],
    push_urls: Arc<BTreeMap<String, String>>,
    operations: Vec<String>,
    pub(super) refs: Arc<Refs>,
}

impl RemoteRevision {
    pub fn push_url(&self, remote: &str) -> Option<&str> {
        self.push_urls.get(remote).map(String::as_str)
    }

    // 提交钩子或另一个客户端可能在提交后修改分支、远端或 HEAD。只有原分支
    // 新增了一次提交且暂存内容没有被替换，才沿用用户先前选择的推送目标。
    pub(super) fn verify_commit(&self, git: &Git<'_>, previous: &Self, local: &str) -> Result<()> {
        let Some(commit) = &self.commit else { return Err(error(messages::STALE)) };
        if self.root != previous.root || self.directory != previous.directory
            || self.head != previous.head || self.head.as_deref() != Some(local)
            || self.config != previous.config || self.index != previous.index
        {
            return Err(error(messages::STALE));
        }
        let output = git.run(&["rev-list", "--parents", "-1", commit, "--"])?;
        let mut ids = super::line(&output)?.split_ascii_whitespace();
        if ids.next() != Some(commit.as_str()) || ids.next() != previous.commit.as_deref() || ids.next().is_some() {
            return Err(error(messages::STALE));
        }
        Ok(())
    }

    // 拉取的 fetch 阶段会更新远端跟踪引用，只允许这些引用变化。
    pub(super) fn after_fetch(&self, previous: &Self, target: &str) -> bool {
        let mut expected = previous.clone();
        expected.refs = self.refs.clone();
        self == &expected
            && self
                .refs
                .0
                .keys()
                .chain(previous.refs.0.keys())
                .all(|name| {
                    if name == target {
                        return true;
                    }
                    let Some((a, b)) = self.refs.0.get(name).zip(previous.refs.0.get(name)) else {
                        return false;
                    };
                    // 允许随目标推进的 origin/HEAD，允许上游同步计数变化，其他身份必须相同。
                    a.upstream == b.upstream
                        && a.symbolic == b.symbolic
                        && (a.oid == b.oid || a.symbolic.as_deref() == Some(target))
                })
    }
}

#[derive(Debug)]
pub(super) struct Entry {
    pub change: WorktreeChange,
    pub old_path: Option<String>,
    pub head_blob: Option<String>,
    pub index_blob: Option<String>,
    pub submodule: bool,
    pub(super) hash_file: bool,
}

#[derive(Debug, Default)]
pub(super) struct Status {
    pub head: Option<String>,
    pub commit: Option<String>,
    pub files: BTreeMap<String, Entry>,
    pub lossy: bool,
    digest: [u8; 32],
}

fn state(code: u8) -> Result<Option<ChangeState>> {
    Ok(match code {
        b'.' => None,
        b'M' => Some(ChangeState::Modified),
        b'A' | b'C' => Some(ChangeState::Added),
        b'D' => Some(ChangeState::Deleted),
        b'R' => Some(ChangeState::Renamed),
        b'T' => Some(ChangeState::Typechange),
        _ => return Err(malformed()),
    })
}

fn blob(raw: &[u8]) -> Result<Option<String>> {
    if matches!(raw.len(), 40 | 64) && raw.iter().all(|&b| b == b'0') {
        return Ok(None);
    }
    Ok(Some(oid(text(raw)?)?.to_owned()))
}

impl Status {
    pub fn read(git: &Git<'_>) -> Result<Self> {
        let out = git.run(&[
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "--branch",
            "-z",
            "--no-ahead-behind",
            "--untracked-files=all",
            "--ignore-submodules=none",
            "--renames",
        ])?;
        Self::parse(&out)
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut status = Self::default();
        let mut saw_head = false;
        let mut saw_oid = false;
        let mut digest = Sha256::new();
        let mut iter = records(data)?;
        while let Some(row) = iter.next() {
            if let Some(value) = row.strip_prefix(b"# branch.oid ") {
                if saw_oid {
                    return Err(malformed());
                }
                saw_oid = true;
                if value != b"(initial)" {
                    status.commit = Some(oid(text(value)?)?.to_owned());
                }
                continue;
            }
            if let Some(name) = row.strip_prefix(b"# branch.head ") {
                if saw_head || name.is_empty() {
                    return Err(malformed());
                }
                saw_head = true;
                if name != b"(detached)" {
                    status.head = Some(text(name)?.to_owned());
                }
                continue;
            }
            if row.starts_with(b"# ") {
                continue;
            }
            digest.update(row);
            digest.update([0]);
            let mut entry = Entry {
                change: WorktreeChange {
                    path: String::new(),
                    staged: None,
                    unstaged: None,
                },
                old_path: None,
                head_blob: None,
                index_blob: None,
                submodule: false,
                hash_file: false,
            };
            let raw_path = if let Some(path) = row.strip_prefix(b"? ") {
                entry.change.unstaged = Some(ChangeState::Untracked);
                // ? 记录不提供模式。生成快照时由设备逐段检查路径，再决定是否计算内容摘要。
                path
            } else {
                let count = match row.first() {
                    Some(b'1') => 9,
                    Some(b'2') => 10,
                    Some(b'u') => 11,
                    _ => return Err(malformed()),
                };
                // 固定前缀按空格分隔，最后一项保留文件名内所有空白、换行和反斜杠。
                let f: Vec<_> = row.splitn(count, |&b| b == b' ').collect();
                if f.len() != count || f[0].len() != 1 || f[1].len() != 2 || f[2].len() != 4 {
                    return Err(malformed());
                }
                entry.submodule = f[2].starts_with(b"S");
                if row[0] == b'u' {
                    entry.change.staged = Some(ChangeState::Conflicted);
                    entry.change.unstaged = Some(ChangeState::Conflicted);
                } else {
                    entry.change.staged = state(f[1][0])?;
                    entry.change.unstaged = state(f[1][1])?;
                    entry.head_blob = blob(f[6])?;
                    entry.index_blob = blob(f[7])?;
                    entry.hash_file = entry.change.unstaged.is_some() && f[5].starts_with(b"100");
                    if row[0] == b'2' {
                        let old = iter.next().ok_or_else(malformed)?;
                        if old.is_empty() || !matches!(f[8].first(), Some(b'R' | b'C')) {
                            return Err(malformed());
                        }
                        digest.update(old);
                        digest.update([0]);
                        status.lossy |= std::str::from_utf8(old).is_err();
                        entry.old_path = Some(String::from_utf8_lossy(old).into_owned());
                    }
                }
                f[count - 1]
            };
            if raw_path.is_empty() {
                return Err(malformed());
            }
            status.lossy |= std::str::from_utf8(raw_path).is_err();
            let path = String::from_utf8_lossy(raw_path).into_owned();
            entry.change.path = path.clone();
            if let Some(existing) = status.files.get_mut(&path) {
                // 取消跟踪后仍留在磁盘的文件同时有 D. 和 ? 两条记录。
                if entry.change.unstaged == Some(ChangeState::Untracked)
                    && existing.change.unstaged.is_none()
                {
                    existing.change.unstaged = entry.change.unstaged;
                    existing.hash_file = entry.hash_file;
                } else {
                    status.lossy = true;
                }
            } else {
                status.files.insert(path, entry);
            }
        }
        if !saw_oid || !saw_head || (status.head.is_none() && status.commit.is_none()) {
            return Err(malformed());
        }
        status.digest = digest.finalize().into();
        Ok(status)
    }

    pub fn conflicts(&self) -> Vec<String> {
        self.files
            .values()
            .filter(|entry| entry.change.staged == Some(ChangeState::Conflicted))
            .map(|entry| entry.change.path.clone())
            .collect()
    }

    fn worktree_digest(&mut self, git: &Git<'_>) -> Result<[u8; 32]> {
        if self.lossy {
            return Ok([0; 32]);
        }
        let entries: Vec<_> = self.files.values_mut().filter(|entry| {
            let untracked = entry.change.unstaged == Some(ChangeState::Untracked)
                && super::check_path(&entry.change.path).is_ok();
            !entry.submodule && (entry.hash_file || untracked)
        }).collect();
        let names: Vec<_> = entries.iter().map(|entry| entry.change.path.as_str()).collect();
        let regular = git.regular_files(&names)?;
        // hash-object 不带 -w，设备端只返回摘要。--stdin-paths 要求逐行 C 引用，
        // 不能把文件名里的换行误作下一条路径，也不能在这里应用 clean 过滤器。
        let mut paths = Vec::new();
        let mut count = 0;
        for (entry, verified) in entries.into_iter().zip(regular) {
            if !verified {
                // 已跟踪的普通文件被换掉时中止。未跟踪的链接等仍可列出，但不读取或暂存。
                if entry.hash_file {
                    return Err(error(messages::SPECIAL));
                }
                continue;
            }
            entry.hash_file = true;
            count += 1;
            paths.push(b'"');
            for b in entry.change.path.bytes() {
                match b {
                    b'"' | b'\\' => paths.extend_from_slice(&[b'\\', b]),
                    b'\n' => paths.extend_from_slice(b"\\n"),
                    b'\r' => paths.extend_from_slice(b"\\r"),
                    _ => paths.push(b),
                }
            }
            paths.extend_from_slice(b"\"\n");
        }
        if paths.is_empty() {
            return Ok([0; 32]);
        }
        let hashes = git.input(&["hash-object", "--no-filters", "--stdin-paths"], &paths)?;
        let rows = text(&hashes)?;
        if rows.lines().count() != count || rows.lines().any(|row| oid(row).is_err()) {
            return Err(malformed());
        }
        // 两个同内容的未跟踪文件若与链接互换，仅比较摘要序列会漏掉实际可暂存路径的变化。
        Ok(Sha256::new().chain_update(paths).chain_update([0]).chain_update(hashes).finalize().into())
    }
}

pub(super) struct State {
    pub revision: RemoteRevision,
    pub status: Status,
    pub remotes: Vec<RemoteInfo>,
}

impl State {
    pub fn read(git: &Git<'_>) -> Result<Self> {
        let (root, directory, at_root) = git.layout()?;
        if !at_root {
            return Err(error(messages::ROOT));
        }
        let mut status = Status::read(git)?;
        let refs = Arc::new(Refs::read(git)?);
        if let Some(branch) = &status.head {
            let target = refs.local(branch).map(|r| &r.oid);
            if target != status.commit.as_ref() {
                return Err(error(domain::INVALID_HEAD_REFERENCE));
            }
        }
        let refs::RemoteConfig { remotes, push_urls, digest: config } = refs::remotes(git)?;
        // 用真实 gitdir 覆盖独立工作树和关联工作树。--cached 避免同名索引条目
        // 使 --others 漏掉操作标志，遇到无法区分的同名路径宁可阻止写操作。
        let markers = git.run(&[
            &format!("--git-dir={directory}"),
            &format!("--work-tree={directory}"),
            "--literal-pathspecs",
            "ls-files",
            "--others",
            "--cached",
            "--deleted",
            "--directory",
            "-t",
            "-z",
            "--",
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
            "index.lock",
        ])?;
        let mut operations = std::collections::BTreeSet::new();
        for item in records(&markers)? {
            let (kind, name) = text(item)?.split_once(' ').ok_or_else(malformed)?;
            // 同名的工作区文件在 gitdir 中不存在时会同时收到 H 和 R。
            let marker = name.split('/').next().ok_or_else(malformed)?;
            if kind == "R" {
                if !name.contains('/') {
                    operations.remove(marker);
                }
            } else {
                operations.insert(marker.to_owned());
            }
        }
        let operations = operations.into_iter().collect();
        let index = git.run(&["ls-files", "--stage", "-v", "-z"])?;
        let revision = RemoteRevision {
            root,
            directory,
            head: status.head.clone(),
            commit: status.commit.clone(),
            status: status.digest,
            index: Sha256::digest(&index).into(),
            worktree: status.worktree_digest(git)?,
            config,
            push_urls: Arc::new(push_urls),
            operations,
            refs,
        };
        Ok(Self {
            revision,
            status,
            remotes,
        })
    }

    pub fn busy(&self) -> bool {
        !self.revision.operations.is_empty()
    }
}

pub fn snapshot(exec: &dyn RemoteExecutor, root: &str) -> Result<RemoteSnapshot> {
    let git = Git::new(exec, root)?;
    let State {
        revision,
        status,
        remotes,
    } = State::read(&git)?;
    let refs = &revision.refs;
    let sync = refs.sync(&git, status.head.as_deref(), None)?;
    let snapshot = RepositorySnapshot {
        branches: refs.branches(status.head.as_deref()),
        tags: refs.tags(),
        remotes,
        stashes: refs::stashes(&git)?,
        conflicts: status.conflicts(),
        head: status.head,
        changes: status
            .files
            .into_values()
            .map(|entry| entry.change)
            .collect(),
        merge_in_progress: revision.operations.iter().any(|s| s == "MERGE_HEAD"),
        rebase_in_progress: revision
            .operations
            .iter()
            .any(|s| matches!(s.as_str(), "rebase-apply" | "rebase-merge" | "REBASE_HEAD")),
        ..RepositorySnapshot::default()
    };
    Ok(RemoteSnapshot {
        snapshot,
        sync,
        revision,
    })
}

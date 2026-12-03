use crate::types::domain_ui_resources;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use bstr::ByteSlice;
use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{BIG5, Encoding, GB18030, UTF_8};
use git2::build::{CheckoutBuilder, RepoBuilder};
use git2::{
    BranchType, CherrypickOptions, Cred, CredentialType, Delta, DiffFormat, DiffOptions, ErrorCode,
    FetchOptions, FetchPrune, IndexAddOption, ProxyOptions, PushOptions, Reference,
    RemoteCallbacks, Repository, ResetType, RevertOptions, Signature, Sort, Status, StatusOptions,
};

use crate::credentials::{CredentialProvider, CredentialRequest, to_git_credential};
use crate::proxy::NetworkProxySettings;
use crate::types::{
    BranchInfo, BranchKind, BranchName, BranchSyncStatus, ChangeState, CloneOptions,
    CommitFileChange, CommitInfo, CommitMessage, CommitRefInfo, CommitRefKind, DiffEncodingChoice,
    DiffEncodingInfo, DiffLine, DiffLineKind, DiffScope, FileDiff, GitError, HistoryScope,
    OperationEvent, RemoteInfo, RemoteName, RepoPath, RepositorySnapshot, ResetMode, Result,
    StashInfo, TagInfo, TagName, WorktreeChange,
};
use smallvec::SmallVec;

mod blame;
mod browse;
mod checkout_carry;
mod commit_trace;
mod config;
mod conflicts;
mod merge;
mod office;
mod partial_stage;
mod rebase;
mod recovery;
mod reflog;
mod search;
mod stash;
mod submodule;
mod worktree_compat;

use worktree_compat::{
    checkout_head_preserving_locked_directories, checkout_index_preserving_locked_directories,
    checkout_tree_preserving_locked_directories, cherrypick_preserving_locked_directories,
    reset_preserving_locked_directories, revert_preserving_locked_directories,
};

#[cfg(test)]
pub(crate) mod test_support;

// 重新导出浏览模式引用种类，供二进制 crate 使用
pub use browse::BrowseRefKind;
pub use checkout_carry::{CarryingCheckoutOutcome, CheckoutAttempt};
pub use config::{GIT_CONFIG_KEYS, GitConfigItemState, GitConfigLevel, GitConfigScope, GitConfigSnapshot};
pub use commit_trace::COMMIT_TRACE_OID_LIMIT;
pub use partial_stage::{LineSelection, SelectedDiffLine, SelectionSide};
pub use search::CodeSearchMatch;

pub(crate) const DIFF_CONTEXT_LINES: u32 = 3;
const BRANCH_SYNC_UNPUSHED_OID_LIMIT: usize = 256;
const DIFF_ENCODING_SAMPLE_LIMIT: usize = 256 * 1024;
/// 全文差异视图使用的上下文行数：取一个足够大的安全值（远超字节预检阈值
/// `FULL_FILE_MAX_BYTES` 所允许的最大行数），让 libgit2 输出整文件作为上下文，
/// 改动行依旧按 Added/Removed 高亮，其余行作为 Context 展示。
/// 注意不能使用 `u32::MAX`：libgit2 内部对该值处理后会把上下文行数当作 0。
pub(crate) const FULL_FILE_CONTEXT_LINES: u32 = 10_000_000;
/// 全文差异视图的字节预检阈值：新旧侧文件体积超过该值则不生成全文差异，
/// 避免超大文件在分配逐行 String 时内存暴涨。UI 据此回退到紧凑差异。
pub(crate) const FULL_FILE_MAX_BYTES: u64 = 3 * 1024 * 1024;
/// 全文差异过大时返回的错误文案，UI 据此识别并回退到紧凑差异。
pub const FULL_FILE_TOO_LARGE_MESSAGE: &str = "文件过大，无法显示全文视图";


/// 全文差异的字节预检：仅在请求全文（`full_context`）时，于分配逐行 String 之前
/// 检查新旧侧文件体积，超过 `FULL_FILE_MAX_BYTES` 则直接返回错误。
///
/// 尺寸不能直接用 delta 自带的 `size`：树对树 diff（历史/贮藏/分支比较）的
/// delta size 恒为 0（树条目不携带大小），预检会形同虚设，因此经
/// `delta_side_size` 读 ODB 对象头取真实大小。
fn guard_full_file_size(
    repo: &Repository,
    diff: &git2::Diff<'_>,
    full_context: bool,
) -> Result<()> {
    if !full_context {
        return Ok(());
    }
    let too_large = diff.deltas().any(|delta| {
        [delta.old_file(), delta.new_file()]
            .into_iter()
            .filter_map(|file| delta_side_size(repo, file))
            .any(|size| size > FULL_FILE_MAX_BYTES)
    });
    if too_large {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FULL_FILE_TOO_LARGE, &[])));
    }
    Ok(())
}

/// 读取 diff 单侧文件的真实大小。delta 自带的 `size` 不可靠（树条目不携带大小，
/// libgit2 只在加载过内容时才回填），因此：
/// - 零 oid（工作区文件）：`size` 来自 stat，直接采用；
/// - 有 oid（树/index blob）：读 ODB 对象头（不加载 blob 内容，避免大对象
///   为取尺寸先整体 inflate 到堆）；读不到时退回 delta size
///   （如空文件 oid 是空内容散列，但对象库里未必存在该 blob 对象）。
/// 缺失侧（Added/Untracked 的旧侧、Deleted 的新侧）由调用方按 delta 状态跳过。
fn delta_side_size(repo: &Repository, file: git2::DiffFile<'_>) -> Option<u64> {
    let id = file.id();
    if id.is_zero() {
        Some(file.size())
    } else {
        Some(
            repo.odb()
                .and_then(|odb| odb.read_header(id).map(|(size, _)| size.max(0) as u64))
                .unwrap_or(file.size()),
        )
    }
}

/// 未跟踪文件的二进制嗅探：工作区 diff 用 `include_untracked` 但不带
/// `show_untracked_content`，libgit2 不会加载内容，也就不会设置 BINARY 标志；
/// 手动读工作区文件前 8KB 查 NUL 字节（与 browse_file_content 的判定规则一致）。
fn workdir_file_is_binary(repo: &Repository, rel_path: &Path) -> bool {
    let Some(workdir) = repo.workdir() else {
        return false;
    };
    let Ok(mut file) = std::fs::File::open(workdir.join(rel_path)) else {
        return false;
    };
    let mut buf = [0u8; 8192];
    let Ok(read) = std::io::Read::read(&mut file, &mut buf) else {
        return false;
    };
    buf[..read].contains(&0)
}

/// 读工作区文件全部字节（Office 文本提取用）；文件缺失或读取失败返回 None。
fn workdir_file_bytes(repo: &Repository, rel_path: &str) -> Option<Vec<u8>> {
    let workdir = repo.workdir()?;
    std::fs::read(workdir.join(rel_path)).ok()
}

/// 已知二进制格式的扩展名兜底：内容检测（NUL 嗅探 / libgit2 BINARY 标志）对
/// 空文件无能为力（新建即空的 .docx 等占位文件），按扩展名判定更符合直觉。
/// 有内容时内容检测总是先命中，这里只补空文件和极少数无 NUL 二进制的场景。
fn path_has_binary_extension(path: &str) -> bool {
    const BINARY_EXTENSIONS: &[&str] = &[
        // 压缩包 / Office 文档
        "zip", "docx", "xlsx", "pptx", "doc", "xls", "ppt", "pdf", "7z", "rar", "gz", "jar",
        // 图片（svg 是文本，不在列）
        "png", "jpg", "jpeg", "gif", "bmp", "ico", "webp", "tif", "tiff", // 音视频
        "mp3", "mp4", "avi", "mov", "wmv", "flac", "ogg", "wav", "mkv",
        // 可执行 / 库 / 字体
        "exe", "dll", "so", "dylib", "msi", "ttf", "otf", "woff", "woff2",
    ];
    let Some(ext) = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
    else {
        return false;
    };
    BINARY_EXTENSIONS.contains(&ext.as_str())
}

/// 根据是否请求全文视图选择上下文行数。
fn diff_context_lines(full_context: bool) -> u32 {
    if full_context {
        FULL_FILE_CONTEXT_LINES
    } else {
        DIFF_CONTEXT_LINES
    }
}

pub trait ProgressEmitter: Send + Sync {
    fn emit(&self, event: OperationEvent);
}

#[derive(Clone, Default)]
pub struct NoopProgress;

impl ProgressEmitter for NoopProgress {
    fn emit(&self, _event: OperationEvent) {}
}

/// 传输进度上报最小间隔：libgit2 每接收一个对象或解析一个增量都会回调，
/// 大仓库（数十万对象）无节流会洪泛 UI 事件通道；阶段切换与阶段完成立即放行。
const TRANSFER_PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferProgressPhase {
    ReceivingObjects,
    ResolvingDeltas,
}

struct TransferProgressTracker {
    min_interval: Duration,
    last_emitted_at: Option<Instant>,
    last_state: Option<(TransferProgressPhase, usize, usize)>,
}

impl TransferProgressTracker {
    fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_emitted_at: None,
            last_state: None,
        }
    }

    fn update(
        &mut self,
        received_objects: usize,
        total_objects: usize,
        indexed_deltas: usize,
        total_deltas: usize,
        now: Instant,
    ) -> Option<String> {
        let (phase, done, total) = if total_deltas > 0 && received_objects >= total_objects {
            (
                TransferProgressPhase::ResolvingDeltas,
                indexed_deltas,
                total_deltas,
            )
        } else if total_objects > 0 {
            (
                TransferProgressPhase::ReceivingObjects,
                received_objects,
                total_objects,
            )
        } else {
            return None;
        };

        let next_state = (phase, done, total);
        if self.last_state == Some(next_state) {
            return None;
        }

        let phase_changed =
            self.last_state.map(|(last_phase, _, _)| last_phase) != Some(phase);
        let phase_completed = done >= total;
        let interval_elapsed = self
            .last_emitted_at
            .is_none_or(|last| now.saturating_duration_since(last) >= self.min_interval);
        if !phase_changed && !phase_completed && !interval_elapsed {
            return None;
        }

        self.last_emitted_at = Some(now);
        self.last_state = Some(next_state);
        let resource = match phase {
            TransferProgressPhase::ReceivingObjects => domain_ui_resources::RECEIVED_OBJECTS,
            TransferProgressPhase::ResolvingDeltas => domain_ui_resources::RESOLVING_DELTAS,
        };
        let done_text = done.to_string();
        let total_text = total.to_string();
        Some(crate::ui_i18n::encode(
            resource,
            &[("value0", &done_text), ("value1", &total_text)],
        ))
    }
}

#[derive(Clone)]
pub struct GitService {
    credential_provider: Arc<dyn CredentialProvider>,
    host_trust_provider: Arc<dyn crate::ssh_host_trust::HostTrustProvider>,
    progress: Arc<dyn ProgressEmitter>,
    remote_context: Arc<Mutex<Option<RemoteOperationContext>>>,
    next_remote_operation_id: Arc<AtomicU64>,
    proxy_settings: Arc<Mutex<NetworkProxySettings>>,
    /// 协作式取消标记：传输进度回调检查它决定是否中止 libgit2 操作。
    /// 默认恒 false；仅克隆等需要用户取消的操作经 `with_cancel_flag` 注入。
    cancelled: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Default)]
pub struct HistoryRefsCache {
    pub(crate) starts: Vec<git2::Oid>,
    pub(crate) refs_by_oid: BTreeMap<git2::Oid, Vec<CommitRefInfo>>,
}

#[derive(Clone, Debug)]
struct RemoteOperationContext {
    repo_path: std::path::PathBuf,
    remote_name: String,
    // 区分同一次 libgit2 认证重试和工作流中的连续远端步骤。
    operation_id: u64,
}

pub(crate) struct RemoteContextGuard {
    context: Arc<Mutex<Option<RemoteOperationContext>>>,
}

impl Drop for RemoteContextGuard {
    fn drop(&mut self) {
        if let Ok(mut context) = self.context.lock() {
            *context = None;
        }
    }
}

impl GitService {
    pub fn new(
        credential_provider: Arc<dyn CredentialProvider>,
        progress: Arc<dyn ProgressEmitter>,
    ) -> Self {
        Self {
            credential_provider,
            host_trust_provider: Arc::new(crate::ssh_host_trust::RejectHostTrust),
            progress,
            remote_context: Arc::new(Mutex::new(None)),
            next_remote_operation_id: Arc::new(AtomicU64::new(1)),
            proxy_settings: Arc::new(Mutex::new(NetworkProxySettings::default())),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn with_host_trust_provider(mut self, provider: Arc<dyn crate::ssh_host_trust::HostTrustProvider>) -> Self {
        self.host_trust_provider = provider;
        self
    }

    pub fn with_cancel_flag(mut self, cancelled: Arc<AtomicBool>) -> Self {
        self.cancelled = cancelled;
        self
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn with_proxy_settings(self, proxy_settings: NetworkProxySettings) -> Self {
        if let Ok(mut current) = self.proxy_settings.lock() {
            *current = proxy_settings;
        }
        self
    }

    pub fn open(&self, path: &RepoPath) -> Result<RepositorySnapshot> {
        let mut repo = Repository::open(&path.0)?;
        self.snapshot(&mut repo)
    }

    pub fn open_fast(&self, path: &RepoPath) -> Result<RepositorySnapshot> {
        let repo = Repository::open(&path.0)?;
        self.fast_snapshot(&repo)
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
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::CLONING, &[("url", &format!("{}", url))])));

        let mut fetch_options = FetchOptions::new();
        fetch_options.remote_callbacks(self.remote_callbacks_for_url(None, Some(url)));
        self.apply_fetch_proxy(&mut fetch_options, Some(url))?;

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

        let mut repo = RepoBuilder::new()
            .fetch_options(fetch_options)
            .with_checkout(checkout)
            .clone(url, &into.0)?;

        // 取消可能在检出阶段才到达（检出回调无法中止 libgit2）；
        // 进入子模块递归前再检查一次，避免取消后继续拉取子模块。
        if self.is_cancelled() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
                domain_ui_resources::CLONE_CANCELLED,
                &[],
            )));
        }
        if options.recursive_submodules {
            self.update_submodules_recursive(&repo)?;
        }

        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::CLONED, &[("url", &format!("{}", url))])));
        self.snapshot(&mut repo)
    }

    pub fn snapshot(&self, repo: &mut Repository) -> Result<RepositorySnapshot> {
        self.snapshot_details(repo)
    }

    pub fn snapshot_after_operation(&self, repo: &mut Repository) -> Result<RepositorySnapshot> {
        let mut snapshot = self.snapshot_metadata(repo)?;
        snapshot.changes = self.status_fast(repo)?;
        Ok(snapshot)
    }

    pub fn fast_snapshot(&self, repo: &Repository) -> Result<RepositorySnapshot> {
        Ok(RepositorySnapshot {
            path: repo
                .workdir()
                .or_else(|| repo.path().parent())
                .unwrap_or_else(|| repo.path())
                .to_path_buf(),
            head: self.head_name(repo),
            branches: self.local_branches(repo)?,
            changes: Vec::new(),
            remotes: Vec::new(),
            tags: Vec::new(),
            stashes: Vec::new(),
            conflicts: Vec::new(),
            merge_in_progress: merge_in_progress(repo),
            merge_message: merge_message(repo),
            rebase_in_progress: rebase_in_progress(repo),
        })
    }

    pub fn snapshot_details(&self, repo: &mut Repository) -> Result<RepositorySnapshot> {
        let branches_started = Instant::now();
        let branches = self.branches(repo)?;
        perf_log(
            "git.snapshot_details.branches",
            branches_started,
            format!("branches={}", branches.len()),
        );
        let status_started = Instant::now();
        let changes = self.status(repo)?;
        perf_log(
            "git.snapshot_details.status",
            status_started,
            format!("changes={}", changes.len()),
        );
        let remotes_started = Instant::now();
        let remotes = self.remotes(repo)?;
        perf_log(
            "git.snapshot_details.remotes",
            remotes_started,
            format!("remotes={}", remotes.len()),
        );
        let tags_started = Instant::now();
        let tags = self.tags(repo)?;
        perf_log(
            "git.snapshot_details.tags",
            tags_started,
            format!("tags={}", tags.len()),
        );
        let stashes_started = Instant::now();
        let stashes = self.stashes(repo)?;
        perf_log(
            "git.snapshot_details.stashes",
            stashes_started,
            format!("stashes={}", stashes.len()),
        );
        let conflicts_started = Instant::now();
        let conflicts = self.conflicts_with_stash_worktree(repo, &stashes)?;
        perf_log(
            "git.snapshot_details.conflicts",
            conflicts_started,
            format!("conflicts={}", conflicts.len()),
        );
        Ok(RepositorySnapshot {
            path: repo
                .workdir()
                .or_else(|| repo.path().parent())
                .unwrap_or_else(|| repo.path())
                .to_path_buf(),
            head: self.head_name(repo),
            branches,
            changes,
            remotes,
            tags,
            stashes,
            conflicts,
            merge_in_progress: merge_in_progress(repo),
            merge_message: merge_message(repo),
            rebase_in_progress: rebase_in_progress(repo),
        })
    }

    pub fn snapshot_metadata(&self, repo: &mut Repository) -> Result<RepositorySnapshot> {
        let branches_started = Instant::now();
        let branches = self.branches(repo)?;
        perf_log(
            "git.snapshot_metadata.branches",
            branches_started,
            format!("branches={}", branches.len()),
        );
        let remotes_started = Instant::now();
        let remotes = self.remotes(repo)?;
        perf_log(
            "git.snapshot_metadata.remotes",
            remotes_started,
            format!("remotes={}", remotes.len()),
        );
        let tags_started = Instant::now();
        let tags = self.tags(repo)?;
        perf_log(
            "git.snapshot_metadata.tags",
            tags_started,
            format!("tags={}", tags.len()),
        );
        let stashes_started = Instant::now();
        let stashes = self.stashes(repo)?;
        perf_log(
            "git.snapshot_metadata.stashes",
            stashes_started,
            format!("stashes={}", stashes.len()),
        );
        let conflicts_started = Instant::now();
        let conflicts = self.conflicts_with_stash_worktree(repo, &stashes)?;
        perf_log(
            "git.snapshot_metadata.conflicts",
            conflicts_started,
            format!("conflicts={}", conflicts.len()),
        );
        Ok(RepositorySnapshot {
            path: repo
                .workdir()
                .or_else(|| repo.path().parent())
                .unwrap_or_else(|| repo.path())
                .to_path_buf(),
            head: self.head_name(repo),
            branches,
            changes: Vec::new(),
            remotes,
            tags,
            stashes,
            conflicts,
            merge_in_progress: merge_in_progress(repo),
            merge_message: merge_message(repo),
            rebase_in_progress: rebase_in_progress(repo),
        })
    }

    pub fn current_branch(&self, repo: &Repository) -> Option<String> {
        self.head_name(repo)
    }

    pub fn branch_sync_status(
        &self,
        repo: &Repository,
        remote: &RemoteName,
    ) -> Result<Option<BranchSyncStatus>> {
        let Some(branch) = self.current_branch(repo) else {
            return Ok(None);
        };
        let Ok(local_branch) = repo.find_branch(&branch, BranchType::Local) else {
            return Ok(None);
        };
        let Some(local_oid) = local_branch.get().target() else {
            return Ok(None);
        };
        let Some((upstream, remote_oid)) =
            self.branch_sync_upstream(repo, remote, &local_branch)?
        else {
            return Ok(None);
        };

        let (ahead, behind) = repo.graph_ahead_behind(local_oid, remote_oid)?;
        let mut walk = repo.revwalk()?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
        walk.push(local_oid)?;
        walk.hide(remote_oid)?;
        let mut unpushed_oids = Vec::with_capacity(ahead.min(BRANCH_SYNC_UNPUSHED_OID_LIMIT));
        for oid in walk {
            if unpushed_oids.len() >= BRANCH_SYNC_UNPUSHED_OID_LIMIT {
                break;
            }
            unpushed_oids.push(oid?.to_string());
        }

        Ok(Some(BranchSyncStatus {
            branch,
            upstream: Some(upstream),
            ahead,
            behind,
            unpushed_oids,
            unpushed_oids_truncated: ahead > BRANCH_SYNC_UNPUSHED_OID_LIMIT,
        }))
    }

    pub fn local_branches(&self, repo: &Repository) -> Result<Vec<BranchInfo>> {
        self.branches_by_type(repo, Some(BranchType::Local))
    }

    pub fn branches(&self, repo: &Repository) -> Result<Vec<BranchInfo>> {
        self.branches_by_type(repo, None)
    }

    fn branches_by_type(
        &self,
        repo: &Repository,
        branch_filter: Option<BranchType>,
    ) -> Result<Vec<BranchInfo>> {
        let mut branches = Vec::new();

        for branch in repo.branches(branch_filter)? {
            let (branch, branch_type) = branch?;
            let Some(name) = branch.name()? else {
                continue;
            };
            // 只解析一次 upstream：既取显示名，也取 ahead/behind 的目标提交。
            let upstream = if branch_type == BranchType::Local {
                branch.upstream().ok()
            } else {
                None
            };
            let upstream_name = upstream
                .as_ref()
                .and_then(|u| u.name().ok().flatten().map(str::to_string));
            let (ahead, behind) = match (
                branch.get().target(),
                upstream.as_ref().and_then(|u| u.get().target()),
            ) {
                (Some(local_oid), Some(upstream_oid)) => {
                    // 单个分支的 upstream 元数据异常（对象库缺提交、悬空引用等）
                    // 不应让整个仓库无法打开：降级为无 ahead/behind 并记录告警。
                    match repo.graph_ahead_behind(local_oid, upstream_oid) {
                        Ok((ahead, behind)) => (Some(ahead), Some(behind)),
                        Err(err) => {
                            tracing::warn!(
                                target: "khaslana::git",
                                "分支 {name} 的 upstream ahead/behind 计算失败：{err}"
                            );
                            (None, None)
                        }
                    }
                }
                _ => (None, None),
            };
            branches.push(BranchInfo {
                name: name.to_string(),
                kind: match branch_type {
                    BranchType::Local => BranchKind::Local,
                    BranchType::Remote => BranchKind::Remote,
                },
                is_head: branch.is_head(),
                upstream: upstream_name,
                ahead,
                behind,
            });
        }

        branches.sort_by(|a, b| {
            let kind = match (&a.kind, &b.kind) {
                (BranchKind::Local, BranchKind::Remote) => std::cmp::Ordering::Less,
                (BranchKind::Remote, BranchKind::Local) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            };
            kind.then_with(|| a.name.cmp(&b.name))
        });
        Ok(branches)
    }

    pub fn status(&self, repo: &Repository) -> Result<Vec<WorktreeChange>> {
        self.status_full(repo)
    }

    pub fn status_fast(&self, repo: &Repository) -> Result<Vec<WorktreeChange>> {
        self.status_with_options(repo, false, false)
    }

    pub fn status_full(&self, repo: &Repository) -> Result<Vec<WorktreeChange>> {
        self.status_with_options(repo, true, true)
    }

    fn status_with_options(
        &self,
        repo: &Repository,
        include_untracked: bool,
        recurse_untracked_dirs: bool,
    ) -> Result<Vec<WorktreeChange>> {
        let started = Instant::now();
        let mut options = StatusOptions::new();
        options
            .include_untracked(include_untracked)
            .recurse_untracked_dirs(recurse_untracked_dirs)
            .renames_head_to_index(true)
            .renames_index_to_workdir(true);

        let statuses = repo.statuses(Some(&mut options))?;
        let mut changes = BTreeMap::<String, WorktreeChange>::new();

        for entry in statuses.iter() {
            // 非 UTF-8 文件名不能让整个仓库状态加载失败：按字节读取并做
            // 有损转换（无法显示的字节替换为 U+FFFD 占位）。
            let path = String::from_utf8_lossy(entry.path_bytes()).into_owned();
            let status = entry.status();
            let change = changes
                .entry(path.clone())
                .or_insert_with(|| WorktreeChange {
                    path,
                    staged: None,
                    unstaged: None,
                });

            if let Some(state) = staged_state(status) {
                change.staged = Some(state);
            }
            if let Some(state) = unstaged_state(status) {
                change.unstaged = Some(state);
            }
        }

        let changes = changes.into_values().collect::<Vec<_>>();
        perf_log(
            if include_untracked {
                "git.status_full"
            } else {
                "git.status_fast"
            },
            started,
            format!(
                "changes={} include_untracked={} recurse_untracked_dirs={}",
                changes.len(),
                include_untracked,
                recurse_untracked_dirs
            ),
        );
        Ok(changes)
    }

    pub fn remotes(&self, repo: &Repository) -> Result<Vec<RemoteInfo>> {
        let remotes = repo.remotes()?;
        let mut infos = remotes.iter().try_fold(Vec::new(), |mut infos, name| {
            if let Some(name) = name? {
                let url = repo
                    .find_remote(name)
                    .ok()
                    .and_then(|remote| remote.url().ok().map(str::to_string))
                    .unwrap_or_default();
                infos.push(RemoteInfo {
                    name: name.to_string(),
                    url,
                    credential_record_id: None,
                });
            }
            Ok::<_, git2::Error>(infos)
        })?;
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(infos)
    }

    pub fn add_remote(
        &self,
        repo: &mut Repository,
        name: &RemoteName,
        url: &str,
    ) -> Result<RepositorySnapshot> {
        validate_remote_name(&name.0)?;
        validate_remote_url(url)?;
        if repo.find_remote(&name.0).is_ok() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_NAME_ALREADY_EXISTS, &[("value0", &format!("{}", name.0))])));
        }
        repo.remote(&name.0, url.trim())?;
        self.snapshot_after_operation(repo)
    }

    pub fn update_remote(
        &self,
        repo: &mut Repository,
        old_name: &RemoteName,
        new_name: &RemoteName,
        url: &str,
    ) -> Result<RepositorySnapshot> {
        validate_remote_name(&old_name.0)?;
        validate_remote_name(&new_name.0)?;
        validate_remote_url(url)?;
        if old_name.0 != new_name.0 {
            if repo.find_remote(&new_name.0).is_ok() {
                return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_NAME_ALREADY_EXISTS, &[("value0", &format!("{}", new_name.0))])));
            }
            repo.remote_rename(&old_name.0, &new_name.0)?;
        } else {
            repo.find_remote(&old_name.0)?;
        }
        repo.remote_set_url(&new_name.0, url.trim())?;
        repo.remote_set_pushurl(&new_name.0, Some(url.trim()))?;
        self.snapshot_after_operation(repo)
    }

    pub fn delete_remote(
        &self,
        repo: &mut Repository,
        name: &RemoteName,
    ) -> Result<RepositorySnapshot> {
        validate_remote_name(&name.0)?;
        repo.remote_delete(&name.0)?;
        self.snapshot_after_operation(repo)
    }

    pub fn tags(&self, repo: &Repository) -> Result<Vec<TagInfo>> {
        let tags = repo.tag_names(None)?;
        let mut tags = tags
            .iter()
            .flatten()
            .flatten()
            .map(|name| TagInfo {
                name: name.to_string(),
            })
            .collect::<Vec<_>>();
        tags.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(tags)
    }

    pub fn stashes(&self, repo: &mut Repository) -> Result<Vec<StashInfo>> {
        let mut stashes = Vec::new();
        repo.stash_foreach(|index, message, oid| {
            stashes.push(StashInfo {
                index,
                message: message.to_string(),
                oid: oid.to_string(),
            });
            true
        })?;
        Ok(stashes)
    }

    pub fn fetch(&self, repo: &mut Repository, remote: &RemoteName) -> Result<RepositorySnapshot> {
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::FETCHING, &[("value0", &format!("{}", remote.0))])));
        self.fetch_remote_refs(repo, remote)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::FETCHED, &[("value0", &format!("{}", remote.0))])));
        self.snapshot_after_operation(repo)
    }

    pub fn refresh(
        &self,
        repo: &mut Repository,
        remote: Option<&RemoteName>,
    ) -> Result<RepositorySnapshot> {
        if let Some(remote) = remote {
            self.progress
                .emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::REFRESHING, &[("value0", &format!("{}", remote.0))])));
            self.fetch_remote_refs(repo, remote)?;
            self.progress
                .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::REFRESHED, &[("value0", &format!("{}", remote.0))])));
        }
        self.snapshot_after_operation(repo)
    }

    pub fn test_proxy(&self, repo: &Repository, remote: &RemoteName) -> Result<()> {
        let _remote_context = self.set_remote_context(repo, remote);
        let mut remote_handle = repo.find_remote(&remote.0)?;
        let remote_url = remote_fetch_url(&remote_handle);
        let proxy_options = self.proxy_options_for_remote(remote_url.as_deref())?;
        let connection = remote_handle.connect_auth(
            git2::Direction::Fetch,
            Some(self.remote_callbacks_for_url(Some(repo), remote_url.as_deref())),
            proxy_options,
        )?;
        connection.list()?;
        Ok(())
    }

    fn fetch_remote_refs(&self, repo: &mut Repository, remote: &RemoteName) -> Result<()> {
        self.fetch_remote_refs_with_refspecs(repo, remote, &[])
    }

    /// 仅拉取目标远端分支对应的单条 refspec，避免大仓多分支场景下拉取远端
    /// 全部分支触发 libgit2 的协商上限（256 个 have / 首个 ACK 即中止）。
    fn fetch_remote_branch(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        remote_branch: &str,
    ) -> Result<()> {
        let refspec = format!(
            "+refs/heads/{remote_branch}:refs/remotes/{}/{remote_branch}",
            remote.0
        );
        self.fetch_remote_refs_with_refspecs(repo, remote, &[refspec.as_str()])
    }

    fn fetch_remote_refs_with_refspecs(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        refspecs: &[&str],
    ) -> Result<()> {
        let _remote_context = self.set_remote_context(repo, remote);
        let mut remote_handle = repo.find_remote(&remote.0)?;
        let mut options = FetchOptions::new();
        let remote_url = remote_fetch_url(&remote_handle);
        options.remote_callbacks(self.remote_callbacks_for_url(Some(repo), remote_url.as_deref()));
        self.apply_fetch_proxy(&mut options, remote_url.as_deref())?;
        // 同步清理当前 refspec 范围内已删除的远端跟踪分支，避免继续显示过期的拉取/推送状态；
        // 传入单分支 refspec 时，libgit2 只会检查该分支的本地跟踪引用，不会误删其他分支。
        options.prune(FetchPrune::On);
        let result = remote_handle.fetch(refspecs, Some(&mut options), Some("khaslana fetch"));
        drop(remote_handle);
        drop(options);
        result?;
        Ok(())
    }

    /// 解析 `pull(repo, remote)` 实际要从该 `remote` 拉取的远端分支名：
    /// 若当前本地分支配置了指向同一 `remote` 的 upstream，则沿用该 upstream 的远端分支名，
    /// 否则回退为与本地分支同名。
    fn pull_target_remote_branch(
        &self,
        repo: &Repository,
        remote: &RemoteName,
        local_branch: &str,
    ) -> String {
        let local_ref_name = format!("refs/heads/{local_branch}");
        let upstream_remote = repo
            .branch_upstream_remote(&local_ref_name)
            .ok()
            .and_then(|buf| buf.as_str().ok().map(str::to_string));
        if upstream_remote.as_deref() == Some(remote.0.as_str()) {
            let remote_prefix = format!("refs/remotes/{}/", remote.0);
            if let Ok(upstream_name) = repo.branch_upstream_name(&local_ref_name)
                && let Some(branch) = upstream_name
                    .as_str()
                    .ok()
                    .and_then(|name| name.strip_prefix(&remote_prefix))
                && !branch.is_empty()
            {
                return branch.to_string();
            }
        }
        local_branch.to_string()
    }

    pub fn pull(&self, repo: &mut Repository, remote: &RemoteName) -> Result<RepositorySnapshot> {
        let head = repo.head()?;
        let branch = head.shorthand().map_err(GitError::from)?.to_string();
        drop(head);
        let target_remote_branch = self.pull_target_remote_branch(repo, remote, &branch);

        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::PULLING, &[("value0", &format!("{}", remote.0))])));
        self.fetch_remote_branch(repo, remote, &target_remote_branch)?;

        let remote_ref = self.remote_ref_for_branch(repo, remote, &branch)?;
        let annotated = repo.reference_to_annotated_commit(&remote_ref)?;
        self.merge_annotated(repo, &annotated, &format!("{}/{}", remote.0, target_remote_branch))?;
        drop(annotated);
        drop(remote_ref);
        // 非快进干净合并自动提交，不保留待确认会话。
        self.complete_clean_merge(repo, &format!("{}/{}", remote.0, target_remote_branch))?;

        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::PULLED, &[("value0", &format!("{}", remote.0))])));
        self.snapshot_after_operation(repo)
    }

    pub fn pull_branch(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        remote_branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        validate_branch_name(&remote_branch.0)?;
        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::PULLING_2, &[("value0", &format!("{}", remote.0)), ("value1", &format!("{}", remote_branch.0))])));
        self.fetch_remote_branch(repo, remote, &remote_branch.0)?;

        let remote_ref = self.remote_ref_for_remote_branch(repo, remote, &remote_branch.0)?;
        let annotated = repo.reference_to_annotated_commit(&remote_ref)?;
        self.merge_annotated(
            repo,
            &annotated,
            &format!("{}/{}", remote.0, remote_branch.0),
        )?;
        drop(annotated);
        drop(remote_ref);
        // 非快进干净合并自动提交，不保留待确认会话。
        self.complete_clean_merge(repo, &format!("{}/{}", remote.0, remote_branch.0))?;

        self.progress.emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::PULLED_2, &[("value0", &format!("{}", remote.0)), ("value1", &format!("{}", remote_branch.0))])));
        self.snapshot_after_operation(repo)
    }

    /// 拉取指定本地分支。当前分支执行正常合并，非当前分支仅允许安全快进。
    pub fn pull_local_branch(
        &self,
        repo: &mut Repository,
        local_branch_name: &BranchName,
    ) -> Result<RepositorySnapshot> {
        validate_branch_name(&local_branch_name.0)?;
        let local_ref_name = format!("refs/heads/{}", local_branch_name.0);
        let remote = repo
            .branch_upstream_remote(&local_ref_name)?
            .as_str()
            .map_err(|_| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_UPSTREAM_REMOTE_NAME_IS_NOT_VALID_UTF_8, &[])))?
            .to_string();
        let upstream_ref_name = repo
            .branch_upstream_name(&local_ref_name)?
            .as_str()
            .map_err(|_| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_UPSTREAM_BRANCH_NAME_IS_NOT_VALID_UTF_8, &[])))?
            .to_string();
        let remote_prefix = format!("refs/remotes/{remote}/");
        let remote_branch = upstream_ref_name
            .strip_prefix(&remote_prefix)
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_IDENTIFY_THE_REMOTE_BRANCH_ASSOCIATED_WITH_THE_LOCAL_BRANCH, &[])))?
            .to_string();

        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::PULLING_LOCAL_BRANCH, &[("value0", &format!("{}", local_branch_name.0)), ("remote", &format!("{}", remote)), ("remote_branch", &format!("{}", remote_branch))])));
        self.fetch_remote_branch(repo, &RemoteName::new(remote.clone()), &remote_branch)?;

        let local_branch = repo.find_branch(&local_branch_name.0, BranchType::Local)?;
        let is_head = local_branch.is_head();
        let local_oid = local_branch
            .get()
            .target()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_LOCAL_BRANCH_HAS_NO_COMMIT_TO_UPDATE, &[])))?;
        let upstream_branch = local_branch.upstream()?;
        let upstream_oid = upstream_branch
            .get()
            .target()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_REMOTE_BRANCH_HAS_NO_COMMIT_TO_PULL, &[])))?;
        let (ahead, behind) = repo.graph_ahead_behind(local_oid, upstream_oid)?;

        if behind == 0 {
            self.progress.emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::LOCAL_BRANCH_IS_UP_TO_DATE, &[("value0", &format!("{}", local_branch_name.0))])));
            drop(upstream_branch);
            drop(local_branch);
            return self.snapshot_after_operation(repo);
        }

        if !is_head {
            if ahead > 0 {
                return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::BRANCH_HAS_DIVERGED_FROM_SWITCH_TO_THAT_BRANCH_BEFORE_PULLING, &[("value0", &format!("{}", local_branch_name.0)), ("remote", &format!("{}", remote)), ("remote_branch", &format!("{}", remote_branch))])));
            }
            drop(upstream_branch);
            drop(local_branch);
            repo.find_reference(&local_ref_name)?.set_target(
                upstream_oid,
                &format!("pull: fast-forward {remote}/{remote_branch}"),
            )?;
        } else {
            let annotated = repo.find_annotated_commit(upstream_oid)?;
            drop(upstream_branch);
            drop(local_branch);
            self.merge_annotated(repo, &annotated, &format!("{remote}/{remote_branch}"))?;
            drop(annotated);
            // 非快进干净合并自动提交，不保留待确认会话。
            self.complete_clean_merge(repo, &format!("{remote}/{remote_branch}"))?;
        }

        self.progress.emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::PULLED_LOCAL_BRANCH, &[("value0", &format!("{}", local_branch_name.0))])));
        self.snapshot_after_operation(repo)
    }

    pub fn push(&self, repo: &mut Repository, remote: &RemoteName) -> Result<RepositorySnapshot> {
        let head = repo.head()?;
        let branch = head.shorthand().map_err(GitError::from)?.to_string();
        drop(head);
        self.push_branch(repo, remote, &BranchName::new(branch), true)
    }

    pub fn push_branch(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        branch: &BranchName,
        set_upstream: bool,
    ) -> Result<RepositorySnapshot> {
        self.push_branch_to(repo, remote, branch, branch, set_upstream)
    }

    pub fn push_branch_to(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        local_branch: &BranchName,
        remote_branch: &BranchName,
        set_upstream: bool,
    ) -> Result<RepositorySnapshot> {
        validate_branch_name(&local_branch.0)?;
        validate_branch_name(&remote_branch.0)?;
        if repo
            .find_branch(&local_branch.0, BranchType::Local)
            .is_err()
        {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::LOCAL_BRANCH_DOES_NOT_EXIST, &[("value0", &format!("{}", local_branch.0))])));
        }
        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::PUSHING_TO, &[("value0", &format!("{}", local_branch.0)), ("value1", &format!("{}", remote.0)), ("value2", &format!("{}", remote_branch.0))])));
        let _remote_context = self.set_remote_context(repo, remote);
        let mut remote_handle = repo.find_remote(&remote.0)?;
        let mut options = PushOptions::new();
        let remote_url = remote_push_url(&remote_handle);
        options.remote_callbacks(self.remote_callbacks_for_url(Some(repo), remote_url.as_deref()));
        self.apply_push_proxy(&mut options, remote_url.as_deref())?;
        let refspec = format!(
            "refs/heads/{}:refs/heads/{}",
            local_branch.0, remote_branch.0
        );
        let result = remote_handle.push(&[refspec.as_str()], Some(&mut options));
        drop(remote_handle);
        drop(options);
        // 常规 non-fast-forward（未拉取远端新提交、或已 fetch 未合并）会被
        // libgit2 在传输前的客户端检查拦下，返回英文 NotFastForward 错误；
        // 统一映射为中文引导，与 push_update_reference 回调的文案一致。
        match result {
            Ok(()) => {}
            Err(err) if err.code() == git2::ErrorCode::NotFastForward => {
                return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::NON_FAST_FORWARD_PUSH, &[])));
            }
            Err(err) => return Err(err.into()),
        }

        if set_upstream && let Ok(mut local) = repo.find_branch(&local_branch.0, BranchType::Local)
        {
            let upstream = format!("{}/{}", remote.0, remote_branch.0);
            let _ = local.set_upstream(Some(&upstream));
        }

        self.progress.emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::PUSHED_TO, &[("value0", &format!("{}", local_branch.0)), ("value1", &format!("{}", remote.0)), ("value2", &format!("{}", remote_branch.0))])));
        self.snapshot_after_operation(repo)
    }

    pub fn set_branch_upstream(
        &self,
        repo: &mut Repository,
        local_branch: &BranchName,
        remote: &RemoteName,
        remote_branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        validate_branch_name(&local_branch.0)?;
        validate_remote_name(&remote.0)?;
        validate_branch_name(&remote_branch.0)?;

        let upstream = format!("{}/{}", remote.0, remote_branch.0);
        match repo.find_branch(&upstream, BranchType::Remote) {
            Ok(branch) if branch.get().target().is_some() => drop(branch),
            _ => return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_BRANCH_DOES_NOT_EXIST, &[("upstream", &format!("{}", upstream))]))),
        }

        let mut branch = repo
            .find_branch(&local_branch.0, BranchType::Local)
            .map_err(|_| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::LOCAL_BRANCH_DOES_NOT_EXIST, &[("value0", &format!("{}", local_branch.0))])))?;
        branch.set_upstream(Some(&upstream))?;
        drop(branch);
        self.snapshot_after_operation(repo)
    }

    pub fn delete_remote_branch(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        remote_branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        validate_remote_name(&remote.0)?;
        validate_branch_name(&remote_branch.0)?;
        let upstream = format!("{}/{}", remote.0, remote_branch.0);
        if repo.find_branch(&upstream, BranchType::Remote).is_err() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_BRANCH_DOES_NOT_EXIST, &[("upstream", &format!("{}", upstream))])));
        }

        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::DELETING_REMOTE_BRANCH, &[("upstream", &format!("{}", upstream))])));
        let _remote_context = self.set_remote_context(repo, remote);
        let mut remote_handle = repo.find_remote(&remote.0)?;
        let mut options = PushOptions::new();
        let remote_url = remote_push_url(&remote_handle);
        options.remote_callbacks(self.remote_callbacks_for_url(Some(repo), remote_url.as_deref()));
        self.apply_push_proxy(&mut options, remote_url.as_deref())?;
        let refspec = format!(":refs/heads/{}", remote_branch.0);
        let result = remote_handle.push(&[refspec.as_str()], Some(&mut options));
        drop(remote_handle);
        drop(options);
        result?;
        drop(_remote_context);

        self.fetch_remote_refs(repo, remote)?;
        self.progress.emit(OperationEvent::Finished(crate::ui_i18n::format(domain_ui_resources::DELETED_REMOTE_BRANCH, &[("upstream", &format!("{}", upstream))])));
        self.snapshot_after_operation(repo)
    }

    pub fn checkout_branch(
        &self,
        repo: &mut Repository,
        branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        let branch_handle = repo.find_branch(&branch.0, BranchType::Local)?;
        let reference = branch_handle.get();
        let target = reference
            .target()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::BRANCH_HAS_NO_TARGET_COMMIT, &[("value0", &format!("{}", branch.0))])))?;
        let object = repo.find_object(target, None)?;

        let mut checkout = CheckoutBuilder::new();
        checkout.safe();
        checkout_tree_preserving_locked_directories(repo, &object, &mut checkout)?;
        let refname = reference.name().map_err(GitError::from)?;
        repo.set_head(refname)?;
        drop(object);
        drop(branch_handle);
        self.snapshot_after_operation(repo)
    }

    pub fn checkout_remote_branch(
        &self,
        repo: &mut Repository,
        remote_branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        let (remote, local_name) = remote_branch_name_parts(&remote_branch.0)?;
        validate_branch_name(local_name)?;

        let remote_branch_handle = repo.find_branch(&remote_branch.0, BranchType::Remote)?;
        let reference = remote_branch_handle.get();
        let target = reference.target().ok_or_else(|| {
            GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_BRANCH_HAS_NO_TARGET_COMMIT, &[("value0", &format!("{}", remote_branch.0))]))
        })?;
        let commit = repo.find_commit(target)?;
        let upstream = format!("{remote}/{local_name}");

        if let Ok(mut local) = repo.find_branch(local_name, BranchType::Local) {
            local.set_upstream(Some(&upstream))?;
        } else {
            let mut local = repo.branch(local_name, &commit, false)?;
            local.set_upstream(Some(&upstream))?;
        }

        drop(commit);
        drop(remote_branch_handle);
        self.checkout_branch(repo, &BranchName::new(local_name))
            .map_err(|err| match err {
                // 冲突（本地修改会被覆盖）保持 git2 原错误：checked 包装层据此
                // 判定是否询问用户贮藏后重试，中文包装会丢掉错误码。
                GitError::Git(git_err) if git_err.code() == ErrorCode::Conflict => {
                    GitError::Git(git_err)
                }
                GitError::Git(git_err) => GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_SWITCH_TO_LOCAL_BRANCH, &[("local_name", &format!("{}", local_name)), ("value0", &format!("{}", git_err.message()))])),
                other => other,
            })
    }

    pub fn checkout_tag(&self, repo: &mut Repository, tag: &TagName) -> Result<RepositorySnapshot> {
        let object = repo.revparse_single(&format!("refs/tags/{}", tag.0))?;
        let commit = object.peel_to_commit()?;
        let mut checkout = CheckoutBuilder::new();
        checkout.safe();
        checkout_tree_preserving_locked_directories(repo, commit.as_object(), &mut checkout)?;
        repo.set_head_detached(commit.id())?;
        drop(commit);
        drop(object);
        self.snapshot_after_operation(repo)
    }

    /// 创建标签。`message` 为 Some 时创建附注标签（tagger 为当前用户），
    /// 否则创建轻量标签；`target_oid` 缺省指向 HEAD。
    pub fn create_tag(
        &self,
        repo: &mut Repository,
        tag: &TagName,
        target_oid: Option<&str>,
        message: Option<&str>,
    ) -> Result<RepositorySnapshot> {
        validate_tag_name(&tag.0)?;
        if repo.find_reference(&format!("refs/tags/{}", tag.0)).is_ok() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::TAG_ALREADY_EXISTS, &[("value0", &format!("{}", tag.0))])));
        }
        let target = match target_oid {
            Some(oid) => self.find_commit_by_oid(repo, oid)?,
            None => repo.head()?.peel_to_commit()?,
        };
        let message = message.filter(|message| !message.trim().is_empty());
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::CREATING_TAG).into()));
        match message {
            Some(message) => {
                let tagger = signature(repo)?;
                repo.tag(&tag.0, target.as_object(), &tagger, message.trim(), false)?;
            }
            None => {
                repo.tag_lightweight(&tag.0, target.as_object(), false)?;
            }
        }
        drop(target);
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::TAG_CREATED).into()));
        self.snapshot_after_operation(repo)
    }

    /// 删除本地标签。
    pub fn delete_tag(&self, repo: &mut Repository, tag: &TagName) -> Result<RepositorySnapshot> {
        if repo
            .find_reference(&format!("refs/tags/{}", tag.0))
            .is_err()
        {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::TAG_DOES_NOT_EXIST, &[("value0", &format!("{}", tag.0))])));
        }
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::DELETING_TAG).into()));
        repo.tag_delete(&tag.0)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::TAG_DELETED).into()));
        self.snapshot_after_operation(repo)
    }

    /// 推送本地标签到远端（`git push <remote> <tag>`）。
    pub fn push_tag(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        tag: &TagName,
    ) -> Result<RepositorySnapshot> {
        validate_tag_name(&tag.0)?;
        if repo
            .find_reference(&format!("refs/tags/{}", tag.0))
            .is_err()
        {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::LOCAL_TAG_DOES_NOT_EXIST, &[("value0", &format!("{}", tag.0))])));
        }
        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::PUSHING_TAG_TO, &[("value0", &format!("{}", tag.0)), ("value1", &format!("{}", remote.0))])));
        self.push_tag_refspec(
            repo,
            remote,
            format!("refs/tags/{}:refs/tags/{}", tag.0, tag.0),
        )?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::TAG_PUSHED).into()));
        self.snapshot_after_operation(repo)
    }

    /// 删除远端标签（`git push <remote> :refs/tags/<tag>`），危险操作需 UI 确认。
    pub fn delete_remote_tag(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        tag: &TagName,
    ) -> Result<RepositorySnapshot> {
        validate_tag_name(&tag.0)?;
        self.progress.emit(OperationEvent::Started(crate::ui_i18n::format(domain_ui_resources::DELETING_REMOTE_TAG, &[("value0", &format!("{}", remote.0)), ("value1", &format!("{}", tag.0))])));
        self.push_tag_refspec(repo, remote, format!(":refs/tags/{}", tag.0))?;
        // 删除后同步远端引用缓存（与删除远端分支一致）。
        self.fetch_remote_refs(repo, remote)?;
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::REMOTE_TAG_DELETED).into()));
        self.snapshot_after_operation(repo)
    }

    /// tag 推送/删除共用的 refspec 执行：与分支推送同一套凭据、代理与
    /// 拒绝上报（push_update_reference 回调）。
    fn push_tag_refspec(
        &self,
        repo: &mut Repository,
        remote: &RemoteName,
        refspec: String,
    ) -> Result<()> {
        let _remote_context = self.set_remote_context(repo, remote);
        let mut remote_handle = repo.find_remote(&remote.0)?;
        let mut options = PushOptions::new();
        let remote_url = remote_push_url(&remote_handle);
        options.remote_callbacks(self.remote_callbacks_for_url(Some(repo), remote_url.as_deref()));
        self.apply_push_proxy(&mut options, remote_url.as_deref())?;
        let result = remote_handle.push(&[refspec.as_str()], Some(&mut options));
        drop(remote_handle);
        drop(options);
        match result {
            Ok(()) => Ok(()),
            Err(err) if err.code() == git2::ErrorCode::NotFastForward => {
                Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::NON_FAST_FORWARD_PUSH, &[])))
            }
            Err(err) => Err(err.into()),
        }
    }

    pub fn create_branch(
        &self,
        repo: &mut Repository,
        branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        self.create_branch_from(repo, branch, None, false)
    }

    pub fn create_branch_from(
        &self,
        repo: &mut Repository,
        branch: &BranchName,
        from: Option<&BranchName>,
        checkout: bool,
    ) -> Result<RepositorySnapshot> {
        validate_branch_name(&branch.0)?;
        if repo.find_branch(&branch.0, BranchType::Local).is_ok() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::BRANCH_NAME_ALREADY_EXISTS, &[("value0", &format!("{}", branch.0))])));
        }
        let commit = if let Some(from) = from {
            self.find_branch_reference(repo, &from.0)?
                .peel_to_commit()?
        } else {
            repo.head()?.peel_to_commit()?
        };
        repo.branch(&branch.0, &commit, false)?;
        drop(commit);
        if checkout {
            return self.checkout_branch(repo, branch);
        }
        self.snapshot_after_operation(repo)
    }

    pub fn delete_branch(
        &self,
        repo: &mut Repository,
        branch: &BranchName,
    ) -> Result<RepositorySnapshot> {
        let mut branch_handle = repo.find_branch(&branch.0, BranchType::Local)?;
        branch_handle.delete()?;
        drop(branch_handle);
        self.snapshot_after_operation(repo)
    }

    /// 批量删除本地分支（仅本地，不涉及远端）。
    ///
    /// 复用 `delete_branch` 的 libgit2 路径，不绕开 `GitService`。
    /// 供工作流 `deleteBranches` 步骤使用：循环内只做删除，快照由调用方统一刷新一次。
    /// 某个分支不存在或无法删除时立即返回错误，已删除的分支不会被回滚。
    pub fn delete_local_branches(&self, repo: &mut Repository, names: &[BranchName]) -> Result<()> {
        for name in names {
            let mut branch_handle = repo.find_branch(&name.0, BranchType::Local)?;
            branch_handle.delete()?;
            drop(branch_handle);
        }
        Ok(())
    }

    pub fn rename_branch(
        &self,
        repo: &mut Repository,
        old: &BranchName,
        new: &BranchName,
    ) -> Result<RepositorySnapshot> {
        validate_branch_name(&new.0)?;
        let mut branch = repo.find_branch(&old.0, BranchType::Local)?;
        branch.rename(&new.0, false)?;
        drop(branch);
        self.snapshot_after_operation(repo)
    }

    pub fn stage_path(&self, repo: &mut Repository, path: &Path) -> Result<RepositorySnapshot> {
        self.stage_paths(repo, [path])
    }

    pub fn stage_paths<'a, I>(&self, repo: &mut Repository, paths: I) -> Result<RepositorySnapshot>
    where
        I: IntoIterator<Item = &'a Path>,
    {
        let mut index = repo.index()?;
        for path in paths {
            if path == Path::new(".") {
                index.add_all(["*"].iter(), IndexAddOption::DEFAULT, None)?;
            } else if repo
                .status_file(path)
                .map(|status| status.contains(Status::WT_DELETED))
                .unwrap_or(false)
            {
                index.remove_path(path)?;
            } else {
                index.add_path(path)?;
            }
        }
        index.write()?;
        self.snapshot_after_operation(repo)
    }

    pub fn unstage_path(&self, repo: &mut Repository, path: &Path) -> Result<RepositorySnapshot> {
        self.unstage_paths(repo, [path])
    }

    pub fn unstage_paths<'a, I>(
        &self,
        repo: &mut Repository,
        paths: I,
    ) -> Result<RepositorySnapshot>
    where
        I: IntoIterator<Item = &'a Path>,
    {
        // reset_default 需要 commit-ish；传 tree 会被 libgit2 再 peel 成 commit 而失败。
        let object = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
        let paths = paths.into_iter().collect::<Vec<_>>();
        repo.reset_default(object.as_ref().map(|commit| commit.as_object()), paths)?;
        drop(object);
        self.snapshot_after_operation(repo)
    }

    pub fn discard_unstaged_path(
        &self,
        repo: &mut Repository,
        path: &Path,
    ) -> Result<RepositorySnapshot> {
        self.discard_unstaged_paths(repo, [path])
    }

    pub fn discard_unstaged_paths<'a, I>(
        &self,
        repo: &mut Repository,
        paths: I,
    ) -> Result<RepositorySnapshot>
    where
        I: IntoIterator<Item = &'a Path>,
    {
        let paths = paths.into_iter().collect::<Vec<_>>();
        for path in &paths {
            self.ensure_path_not_conflicted(repo, path)?;
        }
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::DISCARDING_UNSTAGED_CHANGES).into()));

        let mut index = repo.index()?;
        for path in paths {
            let has_index_entry = index.get_path(path, 0).is_some();
            if has_index_entry {
                let mut checkout = CheckoutBuilder::new();
                checkout.force().path(path).disable_pathspec_match(true);
                checkout_index_preserving_locked_directories(
                    repo,
                    Some(&mut index),
                    &mut checkout,
                )?;
            } else {
                remove_worktree_path(repo, path)?;
            }
        }
        drop(index);

        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::UNSTAGED_CHANGES_DISCARDED).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn discard_all_path(
        &self,
        repo: &mut Repository,
        path: &Path,
    ) -> Result<RepositorySnapshot> {
        self.discard_all_paths(repo, [path])
    }

    pub fn discard_all_paths<'a, I>(
        &self,
        repo: &mut Repository,
        paths: I,
    ) -> Result<RepositorySnapshot>
    where
        I: IntoIterator<Item = &'a Path>,
    {
        let paths = paths.into_iter().collect::<Vec<_>>();
        for path in &paths {
            self.ensure_path_not_conflicted(repo, path)?;
        }
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::DISCARDING_ALL_FILE_CHANGES).into()));

        {
            let head_commit = repo.head().ok().and_then(|head| head.peel_to_commit().ok());
            if let Some(head_commit) = head_commit {
                let head_tree = head_commit.tree()?;
                repo.reset_default(Some(head_commit.as_object()), paths.clone())?;

                for path in paths {
                    let head_has_path = head_tree.get_path(path).is_ok();
                    if head_has_path {
                        let mut checkout = CheckoutBuilder::new();
                        checkout.force().path(path).disable_pathspec_match(true);
                        checkout_head_preserving_locked_directories(repo, &mut checkout)?;
                    } else {
                        let mut index = repo.index()?;
                        let _ = index.remove_path(path);
                        index.write()?;
                        remove_worktree_path(repo, path)?;
                    }
                }
            } else {
                let mut index = repo.index()?;
                for path in &paths {
                    if index.get_path(path, 0).is_none() {
                        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THIS_REPOSITORY_HAS_NO_HEAD_YET_CANNOT_DISCARD_CHANGES_TO_THIS_FILE, &[])));
                    }
                }
                for path in paths {
                    index.remove_path(path)?;
                    remove_worktree_path(repo, path)?;
                }
                index.write()?;
            }
        }

        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::ALL_FILE_CHANGES_DISCARDED).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn commit(
        &self,
        repo: &mut Repository,
        message: &CommitMessage,
    ) -> Result<RepositorySnapshot> {
        if merge::merge_in_progress(repo) {
            return self.finish_merge(repo, message);
        }
        // 变基进行中不允许普通提交：会以单亲 HEAD 创建提交挪走分支，
        // 随后的 cleanup_state 还会删除 rebase-merge 状态目录，剩余待重放
        // 提交直接丢失。变基期间应通过 rebase_continue 推进。
        if rebase_in_progress(repo) {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_REBASE_IS_IN_PROGRESS_CONTINUE_SKIP_OR_ABORT_FROM_THE_REBASE_STATUS_BAR_INSTEAD_OF, &[])));
        }

        let message = message.0.trim();
        if message.is_empty() {
            return Err(GitError::EmptyCommitMessage);
        }

        let mut index = repo.index()?;
        if index.has_conflicts() {
            return Err(GitError::Conflicts(self.conflicts(repo)?));
        }
        let tree_id = index.write_tree()?;
        let parent_commits = parents(repo)?;
        // 空提交守卫：git_commit_create 不拒绝与父提交内容相同的树，必须
        // 自行比较索引树与 HEAD 树；未出生分支上空索引同样只会产出空根提交。
        if parent_commits.first().map(|commit| commit.tree_id()) == Some(tree_id)
            || (parent_commits.is_empty() && index.is_empty())
        {
            return Err(GitError::EmptyCommit);
        }
        let tree = repo.find_tree(tree_id)?;
        let signature = signature(repo)?;
        let parent_refs = parent_commits.iter().collect::<Vec<_>>();

        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parent_refs,
        )?;

        repo.cleanup_state()?;
        drop(tree);
        drop(parent_commits);
        self.snapshot_after_operation(repo)
    }

    /// 修补最后一次提交（`git commit --amend`）：以当前暂存区为树重写 HEAD。
    ///
    /// - `message` 为 `None` 或空白：保留 HEAD 原提交信息（只补文件不改信息的场景）；
    /// - 父提交取 HEAD 的全部父提交（amend 合并提交时保留双亲）；
    /// - 保留原提交的作者与时间戳，提交者为当前用户。
    pub fn amend_commit(
        &self,
        repo: &mut Repository,
        message: Option<&CommitMessage>,
    ) -> Result<RepositorySnapshot> {
        if merge::merge_in_progress(repo) {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_MERGE_IS_IN_PROGRESS_COMPLETE_OR_ABORT_IT_BEFORE_AMENDING_A_COMMIT, &[])));
        }
        if rebase_in_progress(repo) {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_REBASE_IS_IN_PROGRESS_CONTINUE_SKIP_OR_ABORT_FROM_THE_REBASE_STATUS_BAR_BEFORE_AMEN, &[])));
        }
        if repo.head_detached()? {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::HEAD_IS_DETACHED_SWITCH_TO_A_BRANCH_BEFORE_AMENDING_A_COMMIT, &[])));
        }

        let head = repo.head()?;
        if !head.is_branch() {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::HEAD_DOES_NOT_POINT_TO_A_LOCAL_BRANCH_CANNOT_AMEND_A_COMMIT, &[])));
        }
        let head_commit = head.peel_to_commit()?;

        let new_message = match message {
            Some(message) => message.0.trim(),
            None => "",
        };
        let message = if new_message.is_empty() {
            // 保留原提交信息。
            String::from_utf8_lossy(head_commit.message_bytes()).into_owned()
        } else {
            new_message.to_string()
        };

        let mut index = repo.index()?;
        if index.has_conflicts() {
            return Err(GitError::Conflicts(self.conflicts(repo)?));
        }
        let tree_id = index.write_tree()?;
        let tree = repo.find_tree(tree_id)?;

        // 保留 HEAD 的全部父提交与原作者身份（含时间戳）。
        let parent_commits = (0..head_commit.parent_count())
            .map(|index| head_commit.parent(index))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let parent_refs = parent_commits.iter().collect::<Vec<_>>();
        let author = preserved_signature(&head_commit).or_else(|_| signature(repo))?;
        let committer = signature(repo)?;
        let branch_name = head
            .shorthand()
            .map(str::to_string)
            .unwrap_or_else(|_| "main".to_string());

        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::AMENDING_COMMIT).into()));
        // git_commit_create(update_ref) 要求新提交的首父必须是当前 tip，
        // amend 语义恰恰要重写 tip：先不带引用创建提交，再手动前移当前分支。
        let new_oid = repo.commit(None, &author, &committer, &message, &tree, &parent_refs)?;
        repo.reference(
            &format!("refs/heads/{branch_name}"),
            new_oid,
            true,
            "amend: 修补最后一次提交",
        )?;
        repo.cleanup_state()?;
        drop(tree);
        drop(parent_commits);
        drop(head_commit);
        drop(head);
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::COMMIT_AMENDED).into()));
        self.snapshot_after_operation(repo)
    }

    /// HEAD 提交是否已推送到 upstream（upstream 包含 HEAD 即视为已推送）。
    /// 无 upstream 时视为未推送（不可能与远端冲突）。
    pub fn head_is_pushed(&self, repo: &Repository) -> bool {
        let Ok(head) = repo.head() else {
            return false;
        };
        let Some(head_oid) = head.target() else {
            return false;
        };
        let Ok(branch_name) = head.shorthand() else {
            return false;
        };
        let Ok(branch) = repo.find_branch(branch_name, BranchType::Local) else {
            return false;
        };
        let Ok(upstream) = branch.upstream() else {
            return false;
        };
        let Some(upstream_oid) = upstream.get().target() else {
            return false;
        };
        // graph_descendant_of 对相同 oid 返回 false，补等值判断
        //（HEAD 与 upstream 相同即已完全推送）。
        upstream_oid == head_oid
            || repo
                .graph_descendant_of(upstream_oid, head_oid)
                .unwrap_or(false)
    }

    /// 读取 HEAD 提交的完整提交信息（修补模式预填用）；
    /// 未出生 HEAD（空仓库）返回 None。
    pub fn head_commit_message(&self, repo: &Repository) -> Result<Option<String>> {
        let Ok(head) = repo.head() else {
            return Ok(None);
        };
        let Ok(commit) = head.peel_to_commit() else {
            return Ok(None);
        };
        Ok(Some(
            String::from_utf8_lossy(commit.message_bytes()).into_owned(),
        ))
    }

    pub fn commit_and_push(
        &self,
        repo: &mut Repository,
        message: &CommitMessage,
        remote: &RemoteName,
    ) -> Result<std::result::Result<RepositorySnapshot, (RepositorySnapshot, GitError)>> {
        self.commit(repo, message)?;
        match self.push(repo, remote) {
            Ok(snapshot) => Ok(Ok(snapshot)),
            Err(err) => {
                let snapshot = self.snapshot_after_operation(repo)?;
                Ok(Err((snapshot, err)))
            }
        }
    }

    pub fn diff_for_path(
        &self,
        repo: &Repository,
        path: &Path,
        scope: DiffScope,
        full_context: bool,
        encoding: DiffEncodingChoice,
    ) -> Result<FileDiff> {
        self.diff_for_path_with_options(repo, path, scope, full_context, false, encoding)
    }

    pub fn diff_for_path_with_options(
        &self,
        repo: &Repository,
        path: &Path,
        scope: DiffScope,
        full_context: bool,
        ignore_whitespace: bool,
        encoding: DiffEncodingChoice,
    ) -> Result<FileDiff> {
        let mut options = DiffOptions::new();
        options
            .pathspec(path)
            .include_untracked(true)
            // 未跟踪文件输出完整内容（默认只出文件头无正文），
            // 行为对齐 SourceTree：差异区展示整份文件。
            .show_untracked_content(true)
            // 必须配合递归未跟踪目录：pathspec 会把新旧迭代器都限定到文件
            // 完整路径，索引侧对未跟踪路径产出为空，libgit2 对祖先目录条目
            // 若无此 flag 不会下钻（contains_oitem=false），整个子树被跳过
            // → 零 delta → 「没有可显示的文本差异」。根目录未跟踪文件无
            // 祖先目录条目所以不受影响，这也解释了为何只有深层未跟踪文件
            // 出问题。
            .recurse_untracked_dirs(true)
            .ignore_whitespace(ignore_whitespace)
            .context_lines(diff_context_lines(full_context));

        let diff = match scope {
            DiffScope::Staged => {
                let head_tree = repo.head().ok().and_then(|head| head.peel_to_tree().ok());
                repo.diff_tree_to_index(head_tree.as_ref(), None, Some(&mut options))?
            }
            DiffScope::Unstaged => repo.diff_index_to_workdir(None, Some(&mut options))?,
        };

        guard_full_file_size(repo, &diff, full_context)?;
        self.file_diff_from_diff(repo, diff, path_to_git(path), scope, encoding)
    }

    pub fn commit_history(
        &self,
        repo: &Repository,
        scope: HistoryScope,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<CommitInfo>> {
        let (commits, _refs) = self.commit_history_with_refs(repo, scope, offset, limit, None)?;
        Ok(commits)
    }

    pub fn commit_history_with_refs(
        &self,
        repo: &Repository,
        scope: HistoryScope,
        offset: usize,
        limit: usize,
        refs_cache: Option<&HistoryRefsCache>,
    ) -> Result<(Vec<CommitInfo>, HistoryRefsCache)> {
        let refs_cache = match refs_cache {
            Some(cache) => cache.clone(),
            None => self.commit_graph_refs(repo)?,
        };
        match scope {
            HistoryScope::CurrentBranch => self
                .current_branch_commit_graph_with_refs(repo, offset, limit, &refs_cache)
                .map(|commits| (commits, refs_cache)),
            HistoryScope::AllRefs => self
                .commit_graph_with_refs(repo, offset, limit, &refs_cache)
                .map(|commits| (commits, refs_cache)),
        }
    }

    pub fn current_branch_commit_graph(
        &self,
        repo: &Repository,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<CommitInfo>> {
        let refs = self.commit_graph_refs(repo)?;
        self.current_branch_commit_graph_with_refs(repo, offset, limit, &refs)
    }

    fn current_branch_commit_graph_with_refs(
        &self,
        repo: &Repository,
        offset: usize,
        limit: usize,
        refs: &HistoryRefsCache,
    ) -> Result<Vec<CommitInfo>> {
        let mut walk = repo.revwalk()?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;
        if let Err(err) = walk.push_head() {
            if is_empty_head_error(&err) {
                return Ok(Vec::new());
            }
            return Err(err.into());
        }
        self.collect_commit_infos(repo, walk.skip(offset).take(limit), &refs.refs_by_oid)
    }

    pub fn reset_to_commit(
        &self,
        repo: &mut Repository,
        commit_oid: &str,
        mode: ResetMode,
    ) -> Result<RepositorySnapshot> {
        if repo.head_detached()? {
            return Err(GitError::Git(git2::Error::from_str(
                crate::ui_i18n::text(domain_ui_resources::HEAD_IS_DETACHED_CANNOT_RESET_A_BRANCH),
            )));
        }
        let commit = self.find_commit_by_oid(repo, commit_oid)?;
        let reset_type = match mode {
            ResetMode::Soft => ResetType::Soft,
            ResetMode::Mixed => ResetType::Mixed,
            ResetMode::Hard => ResetType::Hard,
        };
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::RESETTING_BRANCH).into()));
        reset_preserving_locked_directories(repo, commit.as_object(), reset_type)?;
        drop(commit);
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::BRANCH_RESET).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn uncommit_to_staged(
        &self,
        repo: &mut Repository,
        commit_oid: &str,
    ) -> Result<RepositorySnapshot> {
        if repo.head_detached()? {
            return Err(GitError::Git(git2::Error::from_str(
                crate::ui_i18n::text(domain_ui_resources::HEAD_IS_DETACHED_CANNOT_RESTORE_A_COMMIT_TO_THE_INDEX),
            )));
        }

        let head = repo.head()?;
        if !head.is_branch() {
            return Err(GitError::Git(git2::Error::from_str(
                crate::ui_i18n::text(domain_ui_resources::HEAD_DOES_NOT_POINT_TO_A_LOCAL_BRANCH_CANNOT_RESTORE_A_COMMIT_TO_THE_INDEX),
            )));
        }
        let Some(head_oid) = head.target() else {
            return Err(GitError::Git(git2::Error::from_str(
                crate::ui_i18n::text(domain_ui_resources::THE_CURRENT_BRANCH_HAS_NO_COMMIT_TO_RESTORE),
            )));
        };

        let commit = self.find_commit_by_oid(repo, commit_oid)?;
        if commit.id() != head_oid {
            return Err(GitError::Git(git2::Error::from_str(
                crate::ui_i18n::text(domain_ui_resources::ONLY_THE_CURRENT_LATEST_COMMIT_CAN_BE_RESTORED_TO_THE_INDEX),
            )));
        }
        let parent_oid = match commit.parent_count() {
            0 => {
                return Err(GitError::Git(git2::Error::from_str(
                    crate::ui_i18n::text(domain_ui_resources::RESTORING_THE_INITIAL_COMMIT_TO_THE_INDEX_IS_NOT_SUPPORTED),
                )));
            }
            1 => commit.parent_id(0)?,
            _ => {
                return Err(GitError::Git(git2::Error::from_str(
                    crate::ui_i18n::text(domain_ui_resources::RESTORING_A_MERGE_COMMIT_TO_THE_INDEX_IS_NOT_SUPPORTED),
                )));
            }
        };

        drop(commit);
        drop(head);

        let parent = repo.find_commit(parent_oid)?;
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::RESTORING_COMMIT_TO_THE_INDEX).into()));
        reset_preserving_locked_directories(repo, parent.as_object(), ResetType::Soft)?;
        drop(parent);
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::COMMIT_RESTORED_TO_THE_INDEX).into()));
        self.snapshot_after_operation(repo)
    }

    fn ensure_clean_before_revert(&self, repo: &Repository, message: &str) -> Result<()> {
        if !self.status_full(repo)?.is_empty() || !self.conflicts(repo)?.is_empty() {
            return Err(GitError::Git(git2::Error::from_str(message)));
        }
        Ok(())
    }

    fn handle_revert_apply_error(&self, repo: &Repository, err: git2::Error) -> Result<()> {
        let conflicts = self.conflicts(repo)?;
        if !conflicts.is_empty() {
            // libgit2 的 revert 会把冲突写入仓库索引；清理 revert 状态文件后，
            // 保留索引冲突供现有冲突工作台继续处理。
            repo.cleanup_state()?;
            return Err(GitError::Conflicts(conflicts));
        }
        Err(err.into())
    }

    fn finish_revert_commit(
        &self,
        repo: &mut Repository,
        message: String,
        finished_label: &'static str,
    ) -> Result<RepositorySnapshot> {
        let mut index = repo.index()?;
        if index.has_conflicts() {
            let conflicts = self.conflicts(repo)?;
            // 成功进入冲突状态时同样清理 revert 状态文件，避免后续手动提交被状态文件干扰。
            repo.cleanup_state()?;
            return Err(GitError::Conflicts(conflicts));
        }

        let tree_oid = index.write_tree()?;
        let tree = repo.find_tree(tree_oid)?;
        let signature = signature(repo)?;
        let head_commit = repo.head()?.peel_to_commit()?;
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            &message,
            &tree,
            &[&head_commit],
        )?;
        repo.cleanup_state()?;
        let mut checkout = CheckoutBuilder::new();
        checkout.force();
        checkout_head_preserving_locked_directories(repo, &mut checkout)?;
        drop(tree);
        drop(head_commit);
        self.progress
            .emit(OperationEvent::Finished(finished_label.into()));
        self.snapshot_after_operation(repo)
    }

    pub fn revert_commit(
        &self,
        repo: &mut Repository,
        commit_oid: &str,
    ) -> Result<RepositorySnapshot> {
        self.ensure_clean_before_revert(repo, crate::ui_i18n::text(domain_ui_resources::COMMIT_STASH_OR_DISCARD_WORKING_TREE_CHANGES_BEFORE_REVERTING_A_COMMIT))?;
        let revert_commit = self.find_commit_by_oid(repo, commit_oid)?;
        if revert_commit.parent_count() > 1 {
            return Err(GitError::Git(git2::Error::from_str(crate::ui_i18n::text(domain_ui_resources::REVERTING_MERGE_COMMITS_IS_NOT_SUPPORTED))));
        }
        let summary = revert_commit.summary().ok().flatten().unwrap_or("commit");
        let message = format!(
            "Revert \"{summary}\"\n\nThis reverts commit {}.",
            revert_commit.id()
        );
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::REVERTING_COMMIT).into()));
        let mut options = RevertOptions::new();
        let revert_result =
            revert_preserving_locked_directories(repo, &revert_commit, &mut options);
        drop(revert_commit);
        if let Err(err) = revert_result {
            self.handle_revert_apply_error(repo, err)?;
        }
        self.finish_revert_commit(repo, message, crate::ui_i18n::text(domain_ui_resources::COMMIT_REVERTED))
    }

    pub fn revert_merge_commit(
        &self,
        repo: &mut Repository,
        commit_oid: &str,
    ) -> Result<RepositorySnapshot> {
        self.ensure_clean_before_revert(repo, crate::ui_i18n::text(domain_ui_resources::COMMIT_STASH_OR_DISCARD_WORKING_TREE_CHANGES_BEFORE_REVERTING_A_MERGE))?;
        let merge_commit = self.find_commit_by_oid(repo, commit_oid)?;
        if merge_commit.parent_count() <= 1 {
            return Err(GitError::Git(git2::Error::from_str(
                crate::ui_i18n::text(domain_ui_resources::THIS_IS_NOT_A_MERGE_COMMIT_USE_REGULAR_COMMIT_REVERT),
            )));
        }
        let summary = merge_commit
            .summary()
            .ok()
            .flatten()
            .unwrap_or("merge commit");
        let message = format!(
            "Revert \"{summary}\"\n\nThis reverts merge commit {}, keeping the first parent side.",
            merge_commit.id()
        );
        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::REVERTING_MERGE_COMMIT).into()));

        // 第一版固定使用 git revert -m 1 语义：保留合并提交的第一父提交主线侧。
        let mut options = RevertOptions::new();
        options.mainline(1);
        let revert_result = revert_preserving_locked_directories(repo, &merge_commit, &mut options);
        drop(merge_commit);
        if let Err(err) = revert_result {
            self.handle_revert_apply_error(repo, err)?;
        }
        self.finish_revert_commit(repo, message, crate::ui_i18n::text(domain_ui_resources::MERGE_REVERTED))
    }

    /// 拣选提交到当前分支（`git cherry-pick`）：把指定提交的改动作为新提交
    /// 重放在 HEAD 之上，保留原作者与原提交信息，提交者为当前用户。
    ///
    /// 冲突时清状态文件并保留索引冲突，由现有冲突工作台处理；解决后通过
    /// 普通提交完成拣选。与 revert 三段式平行实现（差异：作者/信息保留、
    /// 空结果检查），不强行抽象。
    pub fn cherry_pick_commit(
        &self,
        repo: &mut Repository,
        commit_oid: &str,
    ) -> Result<RepositorySnapshot> {
        self.ensure_clean_before_revert(repo, crate::ui_i18n::text(domain_ui_resources::COMMIT_STASH_OR_DISCARD_WORKING_TREE_CHANGES_BEFORE_CHERRY_PICKING))?;
        let pick_commit = self.find_commit_by_oid(repo, commit_oid)?;
        if pick_commit.parent_count() > 1 {
            return Err(GitError::Git(git2::Error::from_str(crate::ui_i18n::text(domain_ui_resources::CHERRY_PICKING_MERGE_COMMITS_IS_NOT_SUPPORTED))));
        }
        // 提前取出作者签名与完整提交信息：cherry-pick 借用检查要求 drop 提交对象。
        let author = preserved_signature(&pick_commit).or_else(|_| signature(repo))?;
        let message = String::from_utf8_lossy(pick_commit.message_bytes()).into_owned();
        let short_oid = pick_commit.id().to_string()[..8].to_string();

        self.progress
            .emit(OperationEvent::Started(crate::ui_i18n::text(domain_ui_resources::CHERRY_PICKING_COMMIT).into()));
        let mut options = CherrypickOptions::new();
        let pick_result =
            cherrypick_preserving_locked_directories(repo, &pick_commit, &mut options);
        drop(pick_commit);
        if let Err(err) = pick_result {
            // 同 revert：冲突写入索引后清状态文件，保留索引冲突供冲突工作台处理。
            let conflicts = self.conflicts(repo)?;
            if !conflicts.is_empty() {
                repo.cleanup_state()?;
                return Err(GitError::Conflicts(conflicts));
            }
            return Err(err.into());
        }
        self.finish_cherry_pick_commit(repo, &message, &author, &short_oid)
    }

    /// cherry-pick 无冲突路径的落提交：空结果检查 + 原作者/原信息提交。
    fn finish_cherry_pick_commit(
        &self,
        repo: &mut Repository,
        message: &str,
        author: &Signature<'static>,
        short_oid: &str,
    ) -> Result<RepositorySnapshot> {
        let mut index = repo.index()?;
        if index.has_conflicts() {
            let conflicts = self.conflicts(repo)?;
            repo.cleanup_state()?;
            return Err(GitError::Conflicts(conflicts));
        }

        let tree_oid = index.write_tree()?;
        // 空结果检查：改动已在当前分支中（如重复拣选）时 tree 与 HEAD 相同，
        // 生成空提交只会制造噪音。
        let head_commit = repo.head()?.peel_to_commit()?;
        if tree_oid == head_commit.tree_id() {
            repo.cleanup_state()?;
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CHANGES_FROM_COMMIT_ARE_ALREADY_IN_THE_CURRENT_BRANCH_CHERRY_PICK_RESULT_IS_EMPTY, &[("short_oid", &format!("{}", short_oid))])));
        }

        let tree = repo.find_tree(tree_oid)?;
        let committer = signature(repo)?;
        repo.commit(
            Some("HEAD"),
            author,
            &committer,
            message,
            &tree,
            &[&head_commit],
        )?;
        repo.cleanup_state()?;
        let mut checkout = CheckoutBuilder::new();
        checkout.force();
        checkout_head_preserving_locked_directories(repo, &mut checkout)?;
        drop(tree);
        drop(head_commit);
        self.progress
            .emit(OperationEvent::Finished(crate::ui_i18n::text(domain_ui_resources::CHERRY_PICK_COMPLETED).into()));
        self.snapshot_after_operation(repo)
    }

    pub fn commit_graph(
        &self,
        repo: &Repository,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<CommitInfo>> {
        let refs = self.commit_graph_refs(repo)?;
        self.commit_graph_with_refs(repo, offset, limit, &refs)
    }

    fn commit_graph_with_refs(
        &self,
        repo: &Repository,
        offset: usize,
        limit: usize,
        refs: &HistoryRefsCache,
    ) -> Result<Vec<CommitInfo>> {
        let mut walk = repo.revwalk()?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)?;

        if refs.starts.is_empty() {
            if let Err(err) = walk.push_head() {
                if is_empty_head_error(&err) {
                    return Ok(Vec::new());
                }
                return Err(err.into());
            }
        } else {
            for oid in &refs.starts {
                walk.push(*oid)?;
            }
        }

        self.collect_commit_infos(repo, walk.skip(offset).take(limit), &refs.refs_by_oid)
    }

    fn collect_commit_infos<I>(
        &self,
        repo: &Repository,
        oids: I,
        refs_by_oid: &BTreeMap<git2::Oid, Vec<CommitRefInfo>>,
    ) -> Result<Vec<CommitInfo>>
    where
        I: IntoIterator<Item = std::result::Result<git2::Oid, git2::Error>>,
    {
        let mut commits = Vec::new();
        for oid in oids {
            let oid = oid?;
            let commit = repo.find_commit(oid)?;
            let author = commit.author();
            let author_name = author.name().unwrap_or(crate::ui_i18n::text(domain_ui_resources::UNKNOWN_AUTHOR)).to_string();
            let committer = commit.committer();
            let committer_name = committer.name().unwrap_or(crate::ui_i18n::text(domain_ui_resources::UNKNOWN_COMMITTER)).to_string();
            let oid_string = oid.to_string();
            let parents = commit
                .parent_ids()
                .map(|parent| parent.to_string())
                .collect::<SmallVec<[String; 2]>>()
                .into_vec();
            commits.push(CommitInfo {
                oid: oid_string.clone(),
                short_oid: oid_string.chars().take(8).collect(),
                summary: commit
                    .summary()
                    .ok()
                    .flatten()
                    .unwrap_or(crate::ui_i18n::text(domain_ui_resources::NO_COMMIT_MESSAGE))
                    .to_string(),
                // message() 对非 UTF-8 编码返回 Err，统一走字节读取 + 有损转换。
                message: String::from_utf8_lossy(commit.message_bytes()).into_owned(),
                author: author_name,
                author_email: author.email().ok().map(str::to_string),
                committer: committer_name,
                committer_email: committer.email().ok().map(str::to_string),
                time: commit.time().seconds(),
                parents,
                refs: refs_by_oid.get(&oid).cloned().unwrap_or_default(),
            });
        }
        Ok(commits)
    }

    pub fn commit_history_refs(&self, repo: &Repository) -> Result<HistoryRefsCache> {
        self.commit_graph_refs(repo)
    }

    fn commit_graph_refs(&self, repo: &Repository) -> Result<HistoryRefsCache> {
        let started = Instant::now();
        let mut starts = Vec::<git2::Oid>::new();
        let mut refs_by_oid = BTreeMap::<git2::Oid, Vec<CommitRefInfo>>::new();

        let branches = match repo.branches(None) {
            Ok(branches) => Some(branches),
            Err(err) if is_empty_head_error(&err) => None,
            Err(err) => return Err(err.into()),
        };
        if let Some(branches) = branches {
            for branch in branches {
                let (branch, branch_type) = branch?;
                let Some(name) = branch.name()? else {
                    continue;
                };
                if branch_type == BranchType::Remote && name.ends_with("/HEAD") {
                    continue;
                }
                let Some(target) = branch.get().target() else {
                    continue;
                };
                if repo.find_commit(target).is_err() {
                    continue;
                }
                starts.push(target);
                refs_by_oid.entry(target).or_default().push(CommitRefInfo {
                    name: name.to_string(),
                    kind: match branch_type {
                        BranchType::Local => CommitRefKind::LocalBranch,
                        BranchType::Remote => CommitRefKind::RemoteBranch,
                    },
                });
            }
        }

        for name in repo.tag_names(None)?.iter().flatten().flatten() {
            let Ok(reference) = repo.find_reference(&format!("refs/tags/{name}")) else {
                continue;
            };
            let Ok(object) = reference.peel(git2::ObjectType::Commit) else {
                continue;
            };
            let Ok(commit) = object.into_commit() else {
                continue;
            };
            let oid = commit.id();
            refs_by_oid.entry(oid).or_default().push(CommitRefInfo {
                name: name.to_string(),
                kind: CommitRefKind::Tag,
            });
        }

        if let Ok(head) = repo.head()
            && let Ok(commit) = head.peel_to_commit()
        {
            let oid = commit.id();
            starts.push(oid);
            refs_by_oid.entry(oid).or_default().push(CommitRefInfo {
                name: "HEAD".to_string(),
                kind: CommitRefKind::Head,
            });
        }

        starts.sort();
        starts.dedup();
        for refs in refs_by_oid.values_mut() {
            refs.sort_by(|a, b| {
                ref_kind_order(&a.kind)
                    .cmp(&ref_kind_order(&b.kind))
                    .then_with(|| a.name.cmp(&b.name))
            });
            refs.dedup_by(|a, b| a.kind == b.kind && a.name == b.name);
        }

        perf_log(
            "git.history.refs",
            started,
            format!(
                "starts={} refs={}",
                starts.len(),
                refs_by_oid.values().map(Vec::len).sum::<usize>()
            ),
        );
        Ok(HistoryRefsCache {
            starts,
            refs_by_oid,
        })
    }

    pub fn commit_files(
        &self,
        repo: &Repository,
        commit_oid: &str,
    ) -> Result<Vec<CommitFileChange>> {
        let commit = self.find_commit_by_oid(repo, commit_oid)?;
        let diff = self.commit_diff(repo, &commit, None, false, false)?;
        let mut files = Vec::new();
        for delta in diff.deltas() {
            let Some(path) = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .map(path_to_git)
            else {
                continue;
            };
            let old_path = delta.old_file().path().map(path_to_git);
            files.push(CommitFileChange {
                path,
                old_path,
                status: change_state_from_delta(delta.status()),
            });
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(files)
    }

    pub fn commit_file_diff(
        &self,
        repo: &Repository,
        commit_oid: &str,
        path: &Path,
        full_context: bool,
        encoding: DiffEncodingChoice,
    ) -> Result<FileDiff> {
        self.commit_file_diff_with_options(repo, commit_oid, path, full_context, false, encoding)
    }

    pub fn commit_file_diff_with_options(
        &self,
        repo: &Repository,
        commit_oid: &str,
        path: &Path,
        full_context: bool,
        ignore_whitespace: bool,
        encoding: DiffEncodingChoice,
    ) -> Result<FileDiff> {
        let commit = self.find_commit_by_oid(repo, commit_oid)?;
        let diff = self.commit_diff(repo, &commit, Some(path), full_context, ignore_whitespace)?;
        guard_full_file_size(repo, &diff, full_context)?;
        self.file_diff_from_diff(repo, diff, path_to_git(path), DiffScope::Staged, encoding)
    }

    pub(crate) fn find_commit_by_oid<'repo>(
        &self,
        repo: &'repo Repository,
        commit_oid: &str,
    ) -> Result<git2::Commit<'repo>> {
        let oid = git2::Oid::from_str(commit_oid)
            .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::INVALID_COMMIT_ID, &[("value0", &format!("{}", err.message()))])))?;
        Ok(repo.find_commit(oid)?)
    }

    fn commit_diff<'repo>(
        &self,
        repo: &'repo Repository,
        commit: &git2::Commit<'repo>,
        path: Option<&Path>,
        full_context: bool,
        ignore_whitespace: bool,
    ) -> Result<git2::Diff<'repo>> {
        let tree = commit.tree()?;
        let parent_tree = if commit.parent_count() > 0 {
            Some(commit.parent(0)?.tree()?)
        } else {
            None
        };
        let mut options = DiffOptions::new();
        options
            .ignore_whitespace(ignore_whitespace)
            .context_lines(diff_context_lines(full_context));
        if let Some(path) = path {
            options.pathspec(path);
        }
        Ok(repo.diff_tree_to_tree(parent_tree.as_ref(), Some(&tree), Some(&mut options))?)
    }

    /// Office 文档的文本化差异：路径命中 docx/xlsx/pptx 时提取两侧文本、
    /// 经 `diff_buffers` 生成行级差异。返回 None 表示不适用或提取失败，
    /// 调用方回退常规二进制处理。
    fn office_file_diff(
        &self,
        repo: &Repository,
        diff: &git2::Diff<'_>,
        path: &str,
        scope: DiffScope,
        encoding: DiffEncodingChoice,
    ) -> Option<FileDiff> {
        if !office::path_has_office_extension(path) {
            return None;
        }
        let delta = diff.deltas().next()?;
        let status = delta.status();
        let untracked = status == git2::Delta::Untracked;
        let old_id = delta.old_file().id();
        let new_id = delta.new_file().id();
        let old_size = (status != git2::Delta::Added && status != git2::Delta::Untracked)
            .then(|| delta_side_size(repo, delta.old_file()))
            .flatten();
        let new_size = (status != git2::Delta::Deleted)
            .then(|| delta_side_size(repo, delta.new_file()))
            .flatten();
        // 先检后载：`delta_side_size` 走 ODB 对象头/stat（不加载内容），任一
        // 侧超限直接回退二进制占位卡——否则紧凑视图（不走 guard_full_file_size）
        // 会先把几百 MB 的 blob 整体 inflate 进内存/把工作区大文件整个
        // fs::read 进来，再被 office_text_lines 的上限拒绝。
        if old_size.is_some_and(|size| size > office::OFFICE_EXTRACT_MAX_FILE_BYTES)
            || new_size.is_some_and(|size| size > office::OFFICE_EXTRACT_MAX_FILE_BYTES)
        {
            return None;
        }

        // 侧字节：优先按 blob id 读 ODB（树/index 侧必经此路）；id 为零
        // （工作区/未跟踪）时读工作区文件，读取失败按提取失败回退。
        let read_blob = |id: git2::Oid| -> Option<Vec<u8>> {
            if id.is_zero() {
                None
            } else {
                repo.find_blob(id).ok().map(|blob| blob.content().to_vec())
            }
        };
        let old_bytes = if status == git2::Delta::Added || status == git2::Delta::Untracked {
            None
        } else {
            Some(read_blob(old_id).or_else(|| {
                // 树对树 diff 的 old 侧理论上必有 blob；退而读工作区只对
                // 未删除的当前文件有意义，这里仅作兜底。
                if status == git2::Delta::Deleted {
                    None
                } else {
                    workdir_file_bytes(repo, path)
                }
            })?)
        };
        let new_bytes = if status == git2::Delta::Deleted {
            None
        } else {
            Some(read_blob(new_id).or_else(|| workdir_file_bytes(repo, path))?)
        };

        let extract = |bytes: &Option<Vec<u8>>| -> Option<String> {
            match bytes.as_ref() {
                Some(bytes) => office::office_text_lines(path, bytes).map(|lines| {
                    // 末尾换行避免「文件末尾无换行」标记行（EOFNL）——
                    // 提取文本是我们合成的，按完整文件处理。
                    let mut text = lines.join("\n");
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text
                }),
                None => Some(String::new()),
            }
        };
        let old_text = extract(&old_bytes)?;
        let new_text = extract(&new_bytes)?;

        let mut options = git2::DiffOptions::new();
        options.context_lines(DIFF_CONTEXT_LINES);
        let mut text_patch = git2::Patch::from_buffers(
            old_text.as_bytes(),
            Some(std::path::Path::new(path)),
            new_text.as_bytes(),
            Some(std::path::Path::new(path)),
            Some(&mut options),
        )
        .ok()?;

        // 文件头行手工合成（buffer diff 的 blob 哈希是内存内容的哈希而非
        // 仓库 blob id，真实路径与 blob 短 id 只有这里知道）；正文行来自
        // buffer diff，行号真实。
        let short = |id: git2::Oid| -> String {
            if id.is_zero() {
                "0000000".to_string()
            } else {
                id.to_string()[..7].to_string()
            }
        };
        let mut lines = vec![
            format!("diff --git a/{path} b/{path}"),
            if old_bytes.is_none() {
                format!("new file mode 100644\nindex 0000000..{}", short(new_id))
            } else if new_bytes.is_none() {
                format!("deleted file mode 100644\nindex {}..0000000", short(old_id))
            } else {
                format!("index {}..{} 100644", short(old_id), short(new_id))
            },
            if old_bytes.is_none() {
                "--- /dev/null".to_string()
            } else {
                format!("--- a/{path}")
            },
            if new_bytes.is_none() {
                "+++ /dev/null".to_string()
            } else {
                format!("+++ b/{path}")
            },
        ]
        .into_iter()
        .map(|content| DiffLine {
            kind: DiffLineKind::Header,
            old_lineno: None,
            new_lineno: None,
            content,
            hunk_index: 0,
        })
        .collect::<Vec<_>>();

        // hunk 分组序号：文件头为 0，@@ 头递增（与常规 diff 一致）。
        let mut hunk_index = 0usize;
        let print_result = text_patch.print(&mut |_delta, _hunk, line| {
            if line.origin() == 'F' {
                // buffer diff 的文件头行被上面的合成头替代。
                return true;
            }
            if line.origin() == 'H' {
                hunk_index += 1;
            }
            let kind = match line.origin() {
                '+' => DiffLineKind::Added,
                '-' => DiffLineKind::Removed,
                'H' => DiffLineKind::Header,
                _ => DiffLineKind::Context,
            };
            let mut content = String::from_utf8_lossy(line.content()).into_owned();
            // 与常规 diff 的 decode_diff_line 一致：剥掉行尾 \n / \r
            //（显示层按行渲染，不携带换行符）。
            if content.ends_with('\n') {
                content.pop();
            }
            if content.ends_with('\r') {
                content.pop();
            }
            lines.push(DiffLine {
                kind,
                old_lineno: line.old_lineno(),
                new_lineno: line.new_lineno(),
                content,
                hunk_index,
            });
            true
        });
        if print_result.is_err() {
            return None;
        }

        Some(FileDiff {
            path: path.to_string(),
            scope,
            // 关键：保持二进制语义（部分暂存/编码/追溯/语法高亮门控全生效），
            // 仅在提取出 lines 时渲染层显示文本。
            is_binary: true,
            untracked,
            old_size,
            new_size,
            encoding: DiffEncodingInfo {
                requested: encoding,
                resolved: DiffEncodingChoice::Utf8,
                lossy: false,
            },
            lines,
        })
    }

    pub(crate) fn file_diff_from_diff(
        &self,
        repo: &Repository,
        diff: git2::Diff<'_>,
        path: String,
        scope: DiffScope,
        encoding: DiffEncodingChoice,
    ) -> Result<FileDiff> {
        // Office Open XML（docx/xlsx/pptx）：提取文本做两侧差异预览。提取
        // 成功时 is_binary 仍为 true（沿用全部二进制门控：无部分暂存/编码/
        // 追溯按钮、无语法高亮），但 lines 携带提取文本行；渲染层对
        // 「is_binary 且有 lines」显示文本行而非占位卡。提取失败（损坏/
        // 加密/超限）返回 None 走下方正常二进制路径。
        if let Some(office_diff) =
            self.office_file_diff(repo, &diff, &path, scope.clone(), encoding)
        {
            return Ok(office_diff);
        }

        let started = Instant::now();
        struct RawDiffLine {
            kind: DiffLineKind,
            old_lineno: Option<u32>,
            new_lineno: Option<u32>,
            content: Vec<u8>,
            hunk_index: usize,
        }

        let mut raw_lines = Vec::new();
        let mut encoding_sample = Vec::new();
        let mut is_binary = false;
        let mut old_size = None;
        let mut new_size = None;
        let mut untracked = false;
        for delta in diff.deltas() {
            let status = delta.status();
            if status == git2::Delta::Untracked {
                untracked = true;
                // 未跟踪文件需手动嗅探是否二进制（内容加载与否不影响 delta 的
                // BINARY 标志时序，保留兜底）。
                if let Some(path) = delta.new_file().path() {
                    is_binary = is_binary || workdir_file_is_binary(repo, path);
                }
            }
            // 按状态区分缺失侧：Added/Untracked 无旧文件，Deleted 无新文件。
            if status != git2::Delta::Added && status != git2::Delta::Untracked {
                old_size = delta_side_size(repo, delta.old_file());
            }
            if status != git2::Delta::Deleted {
                new_size = delta_side_size(repo, delta.new_file());
            }
        }

        // hunk 分组序号：'H'（@@ hunk 头）出现时递增，文件头行为 0。
        let mut hunk_counter = 0usize;
        diff.print(DiffFormat::Patch, |delta, _hunk, line| {
            // 二进制标记在补丁生成时才可靠：libgit2 只有加载内容后才在 delta 上
            // 回填 BINARY 标志（树→index diff 创建阶段不会读取 blob）。
            // 'B' origin 是无 show_binary 时的 "Binary files ... differ" 行，同样视为二进制并跳过该行。
            if delta.flags().contains(git2::DiffFlags::BINARY) || line.origin() == 'B' {
                is_binary = true;
            }
            if line.origin() == 'B' {
                return true;
            }
            let kind = match line.origin() {
                '+' => DiffLineKind::Added,
                '-' => DiffLineKind::Removed,
                'F' => DiffLineKind::Header,
                'H' => {
                    hunk_counter += 1;
                    DiffLineKind::Header
                }
                _ => DiffLineKind::Context,
            };
            let content = line.content();
            if kind != DiffLineKind::Header && encoding_sample.len() < DIFF_ENCODING_SAMPLE_LIMIT {
                let remaining = DIFF_ENCODING_SAMPLE_LIMIT - encoding_sample.len();
                encoding_sample.extend_from_slice(&content[..content.len().min(remaining)]);
            }
            raw_lines.push(RawDiffLine {
                kind,
                old_lineno: line.old_lineno(),
                new_lineno: line.new_lineno(),
                content: content.to_vec(),
                hunk_index: hunk_counter,
            });
            true
        })?;

        let (resolved_encoding, encoding_impl) = resolve_diff_encoding(encoding, &encoding_sample);
        let mut lossy = false;
        let lines = raw_lines
            .into_iter()
            .map(|line| {
                let (content, had_errors) = decode_diff_line(&line.content, encoding_impl);
                lossy |= had_errors;
                DiffLine {
                    kind: line.kind,
                    old_lineno: line.old_lineno,
                    new_lineno: line.new_lineno,
                    // Tab 展开到空格供显示（gpui 文本管线无 tab 宽度，Tab
                    // 缩进的文件会顶格）。部分暂存不消费 FileDiff.lines
                    //（服务端重生成 diff 构造 patch），显示层展开安全；
                    // file_diff_to_patch_text（AI 输入）随之看到展开文本。
                    content: expand_tabs_for_display(&content).into_owned(),
                    hunk_index: line.hunk_index,
                }
            })
            .collect::<Vec<_>>();

        perf_log(
            "git.diff.decode",
            started,
            format!(
                "path={} lines={} sample_bytes={} binary={} encoding={}",
                path,
                lines.len(),
                encoding_sample.len(),
                is_binary,
                resolved_encoding.label()
            ),
        );

        // 扩展名兜底：空文件（如新建即空的 .docx）内容检测无能为力，按已知二进制扩展名判定
        let is_binary = is_binary || path_has_binary_extension(&path);
        Ok(FileDiff {
            path,
            scope,
            is_binary,
            untracked,
            old_size,
            new_size,
            encoding: DiffEncodingInfo {
                requested: encoding,
                resolved: resolved_encoding,
                lossy,
            },
            lines,
        })
    }

    fn head_name(&self, repo: &Repository) -> Option<String> {
        repo.head()
            .ok()
            .and_then(|head| head.shorthand().ok().map(str::to_string))
    }

    fn set_remote_context(&self, repo: &Repository, remote: &RemoteName) -> RemoteContextGuard {
        let repo_path = repo.path().parent().map(Path::to_path_buf);
        if let (Some(repo_path), Ok(mut context)) = (repo_path, self.remote_context.lock()) {
            let operation_id = self
                .next_remote_operation_id
                .fetch_add(1, Ordering::Relaxed);
            *context = Some(RemoteOperationContext {
                repo_path,
                remote_name: remote.0.clone(),
                operation_id,
            });
        }
        RemoteContextGuard {
            context: self.remote_context.clone(),
        }
    }

    pub(crate) fn set_submodule_context(
        &self,
        repo: &Repository,
        name: &str,
    ) -> RemoteContextGuard {
        let repo_path = repo.path().parent().map(Path::to_path_buf);
        if let (Some(repo_path), Ok(mut context)) = (repo_path, self.remote_context.lock()) {
            let operation_id = self
                .next_remote_operation_id
                .fetch_add(1, Ordering::Relaxed);
            *context = Some(RemoteOperationContext {
                repo_path,
                remote_name: name.to_string(),
                operation_id,
            });
        }
        RemoteContextGuard {
            context: self.remote_context.clone(),
        }
    }

    fn proxy_settings(&self) -> NetworkProxySettings {
        self.proxy_settings
            .lock()
            .map(|settings| settings.clone())
            .unwrap_or_default()
    }

    pub(crate) fn apply_fetch_proxy<'a>(
        &self,
        options: &mut FetchOptions<'a>,
        remote_url: Option<&str>,
    ) -> Result<()> {
        let settings = self.proxy_settings();
        crate::ssh_host_trust::ensure_supported_proxy(&settings, remote_url)?;
        settings.apply_to_fetch_options(options, remote_url)
    }

    pub(crate) fn proxy_options_for_remote<'a>(
        &self,
        remote_url: Option<&str>,
    ) -> Result<Option<ProxyOptions<'a>>> {
        let settings = self.proxy_settings();
        crate::ssh_host_trust::ensure_supported_proxy(&settings, remote_url)?;
        settings.proxy_options_for_remote(remote_url)
    }

    fn apply_push_proxy<'a>(
        &self,
        options: &mut PushOptions<'a>,
        remote_url: Option<&str>,
    ) -> Result<()> {
        let settings = self.proxy_settings();
        crate::ssh_host_trust::ensure_supported_proxy(&settings, remote_url)?;
        settings.apply_to_push_options(options, remote_url)
    }

    pub(crate) fn remote_callbacks_for_url<'a>(
        &'a self,
        repo: Option<&'a Repository>,
        remote_url: Option<&str>,
    ) -> RemoteCallbacks<'a> {
        let provider = self.credential_provider.clone();
        let progress = self.progress.clone();
        let config = repo.and_then(|repo| repo.config().ok());
        let remote_context = self.remote_context.clone();
        let cancelled = self.cancelled.clone();

        let mut callbacks = RemoteCallbacks::new();
        crate::ssh_host_trust::install_certificate_check(&mut callbacks, remote_url, self.host_trust_provider.clone());
        let mut transfer_tracker = TransferProgressTracker::new(TRANSFER_PROGRESS_MIN_INTERVAL);
        callbacks.transfer_progress(move |stats| {
            if let Some(message) = transfer_tracker.update(
                stats.received_objects(),
                stats.total_objects(),
                stats.indexed_deltas(),
                stats.total_deltas(),
                Instant::now(),
            ) {
                if stats.total_deltas() > 0 && stats.received_objects() >= stats.total_objects() {
                    progress.emit(OperationEvent::Progress(message));
                } else {
                    progress.emit(OperationEvent::TransferProgress {
                        received_objects: stats.received_objects(),
                        total_objects: stats.total_objects(),
                    });
                }
            }
            // 返回 false 让 libgit2 中止传输；取消只在进度回调检查点生效，
            // 卡在建立连接阶段时需等连接超时或开始传输后才能中止。
            !cancelled.load(Ordering::Relaxed)
        });

        let provider_for_credentials = provider;
        callbacks.credentials(move |url, username_from_url, allowed_types| {
            let context = remote_context
                .lock()
                .ok()
                .and_then(|context| context.clone());
            credential_for_remote(
                config.as_ref(),
                provider_for_credentials.as_ref(),
                url,
                username_from_url,
                allowed_types,
                context,
            )
        });

        // libgit2 对“服务器按引用拒绝”的推送（non-fast-forward、分支保护、
        // hook 拒绝、权限不足）不返回错误，拒绝原因只经本回调的 status 暴露；
        // 不注册则被拒推送会静默“成功”。回调仅在 push 时触发，fetch/clone 不受影响。
        callbacks.push_update_reference(|refname, status| match status {
            None => Ok(()),
            Some(msg) if msg.contains("non-fast-forward") || msg.contains("fetch first") => {
                Err(git2::Error::new(git2::ErrorCode::NotFastForward, git2::ErrorClass::Net, "non-fast-forward"))
            }
            Some(msg) => {
                let name = refname
                    .strip_prefix("refs/heads/")
                    .or_else(|| refname.strip_prefix("refs/tags/"))
                    .unwrap_or(refname);
                Err(git2::Error::from_str(&crate::ui_i18n::format(domain_ui_resources::REMOTE_REJECTED_PUSH_TO, &[("name", &format!("{}", name)), ("msg", &format!("{}", msg))])))
            }
        });
        callbacks
    }

    fn branch_sync_upstream(
        &self,
        repo: &Repository,
        remote: &RemoteName,
        local_branch: &git2::Branch<'_>,
    ) -> Result<Option<(String, git2::Oid)>> {
        if let Ok(upstream) = local_branch.upstream() {
            let name = upstream
                .name()
                .ok()
                .flatten()
                .map(str::to_string)
                .or_else(|| upstream.get().name().ok().map(str::to_string))
                .unwrap_or_else(|| "upstream".to_string());
            if let Some(oid) = upstream.get().target() {
                return Ok(Some((name, oid)));
            }
        }

        let Some(local_name) = local_branch.name().ok().flatten() else {
            return Ok(None);
        };
        match repo.find_branch(&format!("{}/{}", remote.0, local_name), BranchType::Remote) {
            Ok(remote_branch) => {
                let name = remote_branch
                    .name()
                    .ok()
                    .flatten()
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{}/{}", remote.0, local_name));
                Ok(remote_branch.get().target().map(|oid| (name, oid)))
            }
            Err(err) if matches!(err.code(), ErrorCode::NotFound | ErrorCode::InvalidSpec) => {
                Ok(None)
            }
            Err(err) => Err(err.into()),
        }
    }

    fn remote_ref_for_remote_branch<'repo>(
        &self,
        repo: &'repo Repository,
        remote: &RemoteName,
        branch: &str,
    ) -> Result<Reference<'repo>> {
        repo.find_reference(&format!("refs/remotes/{}/{}", remote.0, branch))
            .map_err(|err| {
                if matches!(err.code(), ErrorCode::NotFound | ErrorCode::InvalidSpec) {
                    GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_BRANCH_DOES_NOT_EXIST_2, &[("value0", &format!("{}", remote.0)), ("value1", &format!("{}", branch))]))
                } else {
                    GitError::from(err)
                }
            })
    }

    fn remote_ref_for_branch<'repo>(
        &self,
        repo: &'repo Repository,
        remote: &RemoteName,
        branch: &str,
    ) -> Result<Reference<'repo>> {
        if let Ok(local) = repo.find_branch(branch, BranchType::Local)
            && let Ok(upstream) = local.upstream()
        {
            return Ok(upstream.into_reference());
        }

        repo.find_reference(&format!("refs/remotes/{}/{}", remote.0, branch))
            .map_err(GitError::from)
    }

    fn find_branch_reference<'repo>(
        &self,
        repo: &'repo Repository,
        name: &str,
    ) -> Result<Reference<'repo>> {
        if let Ok(branch) = repo.find_branch(name, BranchType::Local) {
            return Ok(branch.into_reference());
        }
        if let Ok(branch) = repo.find_branch(name, BranchType::Remote) {
            return Ok(branch.into_reference());
        }
        repo.find_reference(name).map_err(GitError::from)
    }

    fn conflicts_with_stash_worktree(
        &self,
        repo: &Repository,
        stashes: &[StashInfo],
    ) -> Result<Vec<String>> {
        let mut conflicts = self.conflicts(repo)?;
        // 贮藏恢复的未跟踪文件碰到目标分支同名文件时，libgit2 可能只在
        // 工作区写入冲突标记。刷新后仍保留提示，直到用户处理标记。
        for stash in stashes {
            for path in self.worktree_conflict_marked_paths(repo, &stash.oid)? {
                if !conflicts.contains(&path) {
                    conflicts.push(path);
                }
            }
        }
        conflicts.sort();
        Ok(conflicts)
    }

    pub(super) fn conflicts(&self, repo: &Repository) -> Result<Vec<String>> {
        let mut conflicts = Vec::new();
        let index = repo.index()?;
        if !index.has_conflicts() {
            return Ok(conflicts);
        }

        let conflicts_iter = index.conflicts()?;
        for conflict in conflicts_iter {
            let conflict = conflict?;
            if let Some(path) = conflict
                .our
                .as_ref()
                .or(conflict.their.as_ref())
                .or(conflict.ancestor.as_ref())
                .and_then(|entry| std::str::from_utf8(&entry.path).ok())
            {
                conflicts.push(path.to_string());
            }
        }
        conflicts.sort();
        conflicts.dedup();
        Ok(conflicts)
    }

    fn ensure_path_not_conflicted(&self, repo: &Repository, path: &Path) -> Result<()> {
        self.ensure_path_not_conflicted_with_action(repo, path, crate::ui_i18n::text(domain_ui_resources::DISCARD_CHANGES))
    }

    fn ensure_path_not_conflicted_with_action(
        &self,
        repo: &Repository,
        path: &Path,
        action: &str,
    ) -> Result<()> {
        let git_path = path_to_git(path);
        if self.conflicts(repo)?.iter().any(|path| path == &git_path) {
            return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THIS_FILE_HAS_CONFLICTS_RESOLVE_THEM_BEFORE_ATTEMPTING_TO, &[("action", &format!("{}", action))])));
        }
        Ok(())
    }
}

fn validate_branch_name(name: &str) -> Result<()> {
    if name.trim().is_empty()
        || name.contains('\\')
        || name.starts_with('-')
        || !git2::Branch::name_is_valid(name)?
    {
        return Err(GitError::InvalidBranchName(name.to_string()));
    }
    Ok(())
}

fn validate_remote_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    let refname = format!("refs/remotes/{trimmed}/HEAD");
    if trimmed.is_empty()
        || trimmed.contains(char::is_whitespace)
        || trimmed.contains('\\')
        || trimmed.starts_with('-')
        || !git2::Reference::is_valid_name(&refname)
    {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::INVALID_REMOTE_NAME, &[("name", &format!("{}", name))])));
    }
    Ok(())
}

/// 标签名校验：拼成完整 refname 后用 libgit2 的引用名校验（覆盖 `~ ^ : \ ? [ *`、
/// `..`、`@{`、以 `.` 开头/结尾等 Git 保留规则），另拒绝空白与 `-` 开头。
fn validate_tag_name(name: &str) -> Result<()> {
    let trimmed = name.trim();
    let refname = format!("refs/tags/{trimmed}");
    if trimmed.is_empty()
        || trimmed.contains(char::is_whitespace)
        || trimmed.contains('\\')
        || trimmed.starts_with('-')
        || !git2::Reference::is_valid_name(&refname)
    {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::INVALID_TAG_NAME, &[("name", &format!("{}", name))])));
    }
    Ok(())
}

fn validate_remote_url(url: &str) -> Result<()> {
    if url.trim().is_empty() {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::REMOTE_URL_CANNOT_BE_EMPTY, &[])));
    }
    Ok(())
}

fn remote_fetch_url(remote: &git2::Remote<'_>) -> Option<String> {
    remote.url().ok().map(str::to_string)
}

fn remote_push_url(remote: &git2::Remote<'_>) -> Option<String> {
    remote
        .pushurl()
        .ok()
        .flatten()
        .or_else(|| remote.url().ok())
        .map(str::to_string)
}

fn remote_branch_name_parts(name: &str) -> Result<(&str, &str)> {
    let Some((remote, branch)) = name.split_once('/') else {
        return Err(GitError::InvalidBranchName(name.to_string()));
    };
    if remote.trim().is_empty() || branch.trim().is_empty() {
        return Err(GitError::InvalidBranchName(name.to_string()));
    }
    Ok((remote, branch))
}

fn staged_state(status: Status) -> Option<ChangeState> {
    if status.contains(Status::CONFLICTED) {
        Some(ChangeState::Conflicted)
    } else if status.contains(Status::INDEX_RENAMED) {
        Some(ChangeState::Renamed)
    } else if status.contains(Status::INDEX_TYPECHANGE) {
        Some(ChangeState::Typechange)
    } else if status.contains(Status::INDEX_NEW) {
        Some(ChangeState::Added)
    } else if status.contains(Status::INDEX_MODIFIED) {
        Some(ChangeState::Modified)
    } else if status.contains(Status::INDEX_DELETED) {
        Some(ChangeState::Deleted)
    } else {
        None
    }
}

fn unstaged_state(status: Status) -> Option<ChangeState> {
    if status.contains(Status::CONFLICTED) {
        Some(ChangeState::Conflicted)
    } else if status.contains(Status::WT_RENAMED) {
        Some(ChangeState::Renamed)
    } else if status.contains(Status::WT_TYPECHANGE) {
        Some(ChangeState::Typechange)
    } else if status.contains(Status::WT_NEW) {
        Some(ChangeState::Untracked)
    } else if status.contains(Status::WT_MODIFIED) {
        Some(ChangeState::Modified)
    } else if status.contains(Status::WT_DELETED) {
        Some(ChangeState::Deleted)
    } else {
        None
    }
}

pub(crate) fn change_state_from_delta(delta: Delta) -> ChangeState {
    match delta {
        Delta::Added => ChangeState::Added,
        Delta::Deleted => ChangeState::Deleted,
        Delta::Renamed => ChangeState::Renamed,
        Delta::Typechange => ChangeState::Typechange,
        Delta::Conflicted => ChangeState::Conflicted,
        _ => ChangeState::Modified,
    }
}

fn ref_kind_order(kind: &CommitRefKind) -> u8 {
    match kind {
        CommitRefKind::Head => 0,
        CommitRefKind::LocalBranch => 1,
        CommitRefKind::RemoteBranch => 2,
        CommitRefKind::Tag => 3,
    }
}

fn is_empty_head_error(err: &git2::Error) -> bool {
    err.code() == ErrorCode::UnbornBranch
        || err.code() == ErrorCode::NotFound
        || err.message().contains("reference 'refs/heads/")
}

fn perf_log(stage: &'static str, started: Instant, details: impl AsRef<str>) {
    if std::env::var_os("KHASLANA_PERF_LOG").is_some() {
        tracing::info!(
            target: "khaslana::perf",
            stage,
            elapsed_ms = started.elapsed().as_millis(),
            "{}",
            details.as_ref()
        );
    }
}

fn resolve_diff_encoding(
    requested: DiffEncodingChoice,
    bytes: &[u8],
) -> (DiffEncodingChoice, &'static Encoding) {
    match requested {
        DiffEncodingChoice::Auto => detect_diff_encoding(bytes),
        DiffEncodingChoice::Utf8 => (DiffEncodingChoice::Utf8, UTF_8),
        DiffEncodingChoice::Gb18030 => (DiffEncodingChoice::Gb18030, GB18030),
        DiffEncodingChoice::Big5 => (DiffEncodingChoice::Big5, BIG5),
    }
}

fn detect_diff_encoding(bytes: &[u8]) -> (DiffEncodingChoice, &'static Encoding) {
    if bytes.find_byte(0).is_some() {
        return (DiffEncodingChoice::Utf8, UTF_8);
    }
    if std::str::from_utf8(bytes).is_ok() {
        return (DiffEncodingChoice::Utf8, UTF_8);
    }

    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let encoding = detector.guess(None, Utf8Detection::Deny);
    if encoding == GB18030 {
        (DiffEncodingChoice::Gb18030, GB18030)
    } else if encoding == BIG5 {
        (DiffEncodingChoice::Big5, BIG5)
    } else {
        let gb18030_score = chinese_decode_score(bytes, GB18030);
        let big5_score = chinese_decode_score(bytes, BIG5);
        if gb18030_score >= big5_score && gb18030_score > 0 {
            (DiffEncodingChoice::Gb18030, GB18030)
        } else if big5_score > 0 {
            (DiffEncodingChoice::Big5, BIG5)
        } else {
            (DiffEncodingChoice::Utf8, UTF_8)
        }
    }
}

fn chinese_decode_score(bytes: &[u8], encoding: &'static Encoding) -> usize {
    let (decoded, _encoding_used, had_errors) = encoding.decode(bytes);
    if had_errors {
        return 0;
    }
    decoded
        .chars()
        .filter(|ch| {
            matches!(
                *ch as u32,
                0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
            )
        })
        .count()
}

fn decode_diff_line(bytes: &[u8], encoding: &'static Encoding) -> (String, bool) {
    let without_lf = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    let trimmed = without_lf.strip_suffix(b"\r").unwrap_or(without_lf);
    let (decoded, _encoding_used, had_errors) = encoding.decode(trimmed);
    (decoded.into_owned(), had_errors)
}

/// 显示层 Tab 展开：把 '\t' 按显示列展开到 4 列对齐。gpui 的 DirectWrite
/// 文本管线没有 tab 宽度（无 tab stop、字体 cmap 无 U+0009 字形 → 零宽），
/// Tab 缩进的文件在文本视图会全部顶格；空格不受影响。**仅用于只读视图的
/// 数据层**（差异/追溯/浏览内容）——冲突工作台的内容会应用回工作区，
/// Office 提取文本用 '\t' 作单元格分隔，均严禁展开。列按字符数计（CJK
/// 不加倍）：Tab 几乎只在行首，保持简单可预测。无 tab 的行走借用快速
/// 路径，不产生分配。
pub(crate) fn expand_tabs_for_display(line: &str) -> std::borrow::Cow<'_, str> {
    const TAB_WIDTH: usize = 4;
    if !line.contains('\t') {
        return std::borrow::Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len() + TAB_WIDTH);
    let mut column = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = TAB_WIDTH - (column % TAB_WIDTH);
            for _ in 0..spaces {
                out.push(' ');
            }
            column += spaces;
        } else {
            out.push(ch);
            column += 1;
        }
    }
    std::borrow::Cow::Owned(out)
}

pub(crate) fn signature(repo: &Repository) -> Result<Signature<'static>> {
    repo.signature()
        .or_else(|_| Signature::now("Khaslana", "khaslana@example.invalid"))
        .map_err(GitError::from)
}

/// 从既有提交提取作者签名（保留名字、邮箱与时间戳），供 amend / cherry-pick
/// 重用原作者身份；字段缺失时报错，由调用方回退到当前用户签名。
fn preserved_signature(
    commit: &git2::Commit<'_>,
) -> std::result::Result<Signature<'static>, git2::Error> {
    let author = commit.author();
    // git2 0.21 的 name()/email() 返回 Result（非 UTF-8 时 Err）。
    let name = author
        .name()
        .map_err(|_| git2::Error::from_str(crate::ui_i18n::text(domain_ui_resources::THE_COMMIT_AUTHOR_NAME_IS_MISSING)))?;
    let email = author
        .email()
        .map_err(|_| git2::Error::from_str(crate::ui_i18n::text(domain_ui_resources::THE_COMMIT_AUTHOR_EMAIL_IS_MISSING)))?;
    git2::Signature::new(name, email, &author.when())
}

/// 检测是否有普通合并正在进行。
pub(crate) fn merge_in_progress(repo: &Repository) -> bool {
    merge::merge_in_progress(repo)
}

/// 读取 libgit2 为当前合并准备的默认提交信息。
fn merge_message(repo: &Repository) -> Option<String> {
    merge::merge_message(repo)
}

/// 检测是否有变基正在进行：检查 `.git/rebase-merge` 或 `rebase-apply` 目录是否存在。
pub(crate) fn rebase_in_progress(repo: &Repository) -> bool {
    let path = repo.path();
    path.join("rebase-merge").exists() || path.join("rebase-apply").exists()
}

fn parents(repo: &Repository) -> Result<Vec<git2::Commit<'_>>> {
    if let Ok(head) = repo.head() {
        if let Ok(commit) = head.peel_to_commit() {
            return Ok(vec![commit]);
        }
    }
    Ok(Vec::new())
}

fn credential_for_remote(
    _config: Option<&git2::Config>,
    provider: &dyn CredentialProvider,
    url: &str,
    username_from_url: Option<&str>,
    allowed_types: CredentialType,
    context: Option<RemoteOperationContext>,
) -> std::result::Result<Cred, git2::Error> {
    let request = CredentialRequest {
        url: url.to_string(),
        username_from_url: username_from_url.map(str::to_string),
        allowed_types,
        repo_path: context.as_ref().map(|context| context.repo_path.clone()),
        remote_name: context.as_ref().map(|context| context.remote_name.clone()),
        operation_id: context.map(|context| context.operation_id),
    };
    match provider.credential_for(request.clone()) {
        Ok(Some(credential)) => to_git_credential(&request, credential),
        Ok(None) => Err(git2::Error::from_str(&crate::ui_i18n::format(domain_ui_resources::AUTHENTICATION_IS_REQUIRED_TO_ACCESS, &[("url", &format!("{}", url))]))),
        Err(err) => Err(git2::Error::from_str(&err.to_string())),
    }
}

pub(crate) fn path_to_git(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn ensure_worktree_relative_path(path: &Path, action: &str) -> Result<()> {
    if path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Ok(());
    }

    Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::INVALID_FILE_PATH, &[("action", &format!("{}", action))])))
}

fn remove_worktree_path(repo: &Repository, path: &Path) -> Result<()> {
    ensure_worktree_relative_path(path, crate::ui_i18n::text(domain_ui_resources::CANNOT_DISCARD_CHANGES))?;

    let workdir = repo
        .workdir()
        .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE_CANNOT_DISCARD_FILE_CHANGES, &[])))?;
    let full_path = workdir.join(path);
    let metadata = match fs::symlink_metadata(&full_path) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(GitError::Io(err)),
    };

    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        fs::remove_dir_all(full_path)?;
    } else {
        fs::remove_file(full_path)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/git.rs"]
mod tests;

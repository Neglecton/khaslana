//! 本地、0 Token 精准过期标脏（Staleness）与大纲结构漂移计算。
//!
//! 关键防误报与性能约束：
//! 1. `Direct`：对带行区间的 `cited_file` 与 `cited_symbol`，直接利用 `git2::DiffHunk` 的
//!    `old_start..old_start+old_lines`（即 `base` 侧旧行号）做区间重叠判定，区间外修改不误报；
//!    `owned_file` 仅在删除、重命名或大幅改动时判 `Direct`，小改降为 `Touched`；
//! 2. `Indirect`：严格读取页面自身的 `base_commit_oid` 快照库查询 1 跳调用影响，
//!    **绝不触发 HEAD 全量建库**；base 快照已被 GC 清理时静默降级；
//! 3. `BaseUnavailable`：当 rebase / amend / gc / 浅克隆导致 `base_commit_oid` 不可达时，
//!    单页标为 `BaseUnavailable` 且不中断其他页面标脏；
//! 4. 合并/变基进行中（`RepositoryState` 非 Clean）暂停标脏与生成。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use git2::{Delta, DiffFindOptions, DiffOptions, Patch, Repository, RepositoryState};

use crate::code_index::{existing_commit_snapshot, impacted_symbols_for_files};
use crate::types::domain_ui_resources;
use crate::types::Result;

use super::{
    BranchMismatchInfo, OutlineDriftInfo, PageStaleness, RepoStalenessReport, WikiDepKind,
    WikiPageDep, WikiPageRecord, WikiPageStatus, WikiStateRecord, WikiSymbolNoteRecord,
    is_vendor_or_generated_path, wiki_error,
};

/// `owned_file` 视为大幅变动的最小变更行数与最小比例阈值。
const OWNED_FILE_MAJOR_CHANGED_LINES: usize = 30;
const OWNED_FILE_MAJOR_RATIO_PERCENT: usize = 15;

/// `OutlineDrift` 触发阈值：新增/删除代码文件总数 >= 5 且占比 >= 15%。
const OUTLINE_DRIFT_MIN_CHANGED_FILES: usize = 5;
const OUTLINE_DRIFT_MIN_RATIO_PERCENT: usize = 15;

/// 单文件在 `base..head` 中的变更细节（仅面向 base 侧路径与旧行号区间）。
#[derive(Clone, Debug, Default)]
struct BaseFileDiffDetail {
    deleted_or_renamed: bool,
    changed_lines: usize,
    old_total_lines: usize,
    /// `base` 侧受影响的 1-based 闭区间列表（纯插入 hunk 映射为锚点邻接行）。
    old_hunk_ranges: Vec<(u32, u32)>,
}

/// 一次 `base_commit..head_commit` 的差异缓存，同基准多页共享计算结果。
struct CommitDiffSummary {
    changed_base_paths: Vec<String>,
    by_base_path: HashMap<String, BaseFileDiffDetail>,
}

/// 解析仓库当前 HEAD 分支名与 Commit OID（unborn HEAD 时返回 `WIKI_EMPTY_REPOSITORY`）。
pub fn resolve_current_head(repo_path: &Path) -> Result<(String, String, bool)> {
    let repo = crate::GitService::open_repository(repo_path)?;
    let paused = !matches!(repo.state(), RepositoryState::Clean);
    let head = repo
        .head()
        .map_err(|_| wiki_error(domain_ui_resources::WIKI_EMPTY_REPOSITORY, &[]))?;
    let commit = head
        .peel_to_commit()
        .map_err(|_| wiki_error(domain_ui_resources::WIKI_EMPTY_REPOSITORY, &[]))?;
    let branch_name = if head.is_branch() {
        head.shorthand().unwrap_or("HEAD").to_string()
    } else {
        format!("HEAD@{}", short_oid(&commit.id().to_string()))
    };
    Ok((branch_name, commit.id().to_string(), paused))
}

/// 计算整个仓库的 Wiki 过期报告（切分支提示 + 结构漂移 + 每页精准标脏）。
pub fn compute_repo_staleness(
    repo_path: &Path,
    data_dir: &Path,
    state: &WikiStateRecord,
    pages: &[WikiPageRecord],
    deps_by_page: &HashMap<String, Vec<WikiPageDep>>,
) -> Result<RepoStalenessReport> {
    let repo = crate::GitService::open_repository(repo_path)?;
    let paused_for_git_op = !matches!(repo.state(), RepositoryState::Clean);
    let Ok(head_ref) = repo.head() else {
        return Ok(RepoStalenessReport {
            paused_for_git_op,
            ..Default::default()
        });
    };
    let Ok(head_commit) = head_ref.peel_to_commit() else {
        return Ok(RepoStalenessReport {
            paused_for_git_op,
            ..Default::default()
        });
    };
    let head_oid = head_commit.id().to_string();
    let current_branch = if head_ref.is_branch() {
        head_ref.shorthand().unwrap_or("HEAD").to_string()
    } else {
        format!("HEAD@{}", short_oid(&head_oid))
    };

    let mut report = RepoStalenessReport {
        head_commit_oid: head_oid.clone(),
        current_branch: current_branch.clone(),
        paused_for_git_op,
        branch_mismatch: None,
        outline_drift: None,
        pages: HashMap::new(),
    };

    // 合并或变基进行中时 HEAD 处于临时中间态，暂停标脏计算。
    if paused_for_git_op {
        return Ok(report);
    }

    let head_tree = head_commit.tree()?;

    // 1. 切分支保护信息与大纲结构漂移计算。
    if !state.outline_commit_oid.is_empty() {
        if let Ok(outline_oid) = crate::git::object_id::full_oid(repo.object_format(), &state.outline_commit_oid)
            && let Ok(outline_commit) = repo.find_commit(outline_oid)
            && let Ok(outline_tree) = outline_commit.tree()
        {
            if !state.branch_name.is_empty() && state.branch_name != current_branch {
                let changed_files = count_tree_diff_files(&repo, &outline_tree, &head_tree);
                report.branch_mismatch = Some(BranchMismatchInfo {
                    wiki_branch: state.branch_name.clone(),
                    wiki_commit_oid: state.outline_commit_oid.clone(),
                    current_branch: current_branch.clone(),
                    current_commit_oid: head_oid.clone(),
                    changed_files,
                });
            }
            if state.outline_commit_oid != head_oid {
                report.outline_drift =
                    compute_outline_drift(&repo, &outline_tree, &head_tree).unwrap_or(None);
            }
        } else if !state.branch_name.is_empty() && state.branch_name != current_branch {
            report.branch_mismatch = Some(BranchMismatchInfo {
                wiki_branch: state.branch_name.clone(),
                wiki_commit_oid: state.outline_commit_oid.clone(),
                current_branch: current_branch.clone(),
                current_commit_oid: head_oid.clone(),
                changed_files: 0,
            });
        }
    }

    // 2. 逐页计算精准标脏（同 `base_commit_oid` 共享 diff 与 base 快照影响面缓存）。
    let mut diff_cache: HashMap<String, Option<CommitDiffSummary>> = HashMap::new();
    let mut indirect_cache: HashMap<String, HashSet<String>> = HashMap::new();

    for page in pages {
        // 失败或生成中仍展示上次成功的正文，其来源过期状态不能被进度覆盖。
        if page.markdown.trim().is_empty() && page.status != WikiPageStatus::Ready {
            continue;
        }
        if page.base_commit_oid.is_empty() {
            if !page.markdown.trim().is_empty() {
                report.pages.insert(page.slug.clone(), PageStaleness::BaseUnavailable { commit_oid: String::new() });
            }
            continue;
        }
        if page.base_commit_oid == head_oid {
            report.pages.insert(page.slug.clone(), PageStaleness::Fresh);
            continue;
        }

        let diff_summary = get_or_compute_diff(&mut diff_cache, &repo, &page.base_commit_oid, &head_tree);
        let Some(diff_summary) = diff_summary else {
            // 基准提交因 rebase / gc / 浅克隆不可达：单页标红，不中断其余页面。
            report.pages.insert(
                page.slug.clone(),
                PageStaleness::BaseUnavailable {
                    commit_oid: page.base_commit_oid.clone(),
                },
            );
            continue;
        };

        let deps = deps_by_page
            .get(&page.slug)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let staleness = evaluate_page_staleness(
            repo_path,
            data_dir,
            &page.base_commit_oid,
            deps,
            diff_summary,
            &mut indirect_cache,
        );
        report.pages.insert(page.slug.clone(), staleness);
    }

    Ok(report)
}

/// 单符号 AI 深度解读缓存的按需懒标脏（仅在打开该符号聚焦视图时调用）。
///
/// 按设计约束：直接做定义行区间 hunk 重叠判定；若旧基准提交不可达则判 `BaseUnavailable`，
/// 不触发重建任何旧快照。
pub fn compute_symbol_note_staleness(
    repo_path: &Path,
    note: &WikiSymbolNoteRecord,
) -> Result<PageStaleness> {
    if note.status != WikiPageStatus::Ready || note.base_commit_oid.is_empty() {
        return Ok(PageStaleness::Fresh);
    }
    let repo = crate::GitService::open_repository(repo_path)?;
    if !matches!(repo.state(), RepositoryState::Clean) {
        return Ok(PageStaleness::Fresh);
    }
    let Ok(head_commit) = repo.head().and_then(|h| h.peel_to_commit()) else {
        return Ok(PageStaleness::Fresh);
    };
    let head_oid = head_commit.id().to_string();
    if note.base_commit_oid == head_oid {
        return Ok(PageStaleness::Fresh);
    }
    let head_tree = head_commit.tree()?;
    let Some(summary) = compute_commit_diff_summary(
        &repo, &note.base_commit_oid, &head_tree, Some(&note.file_path),
    ) else {
        return Ok(PageStaleness::BaseUnavailable {
            commit_oid: note.base_commit_oid.clone(),
        });
    };
    if let Some(detail) = summary.by_base_path.get(&note.file_path) {
        let hit = detail.deleted_or_renamed
            || note.start_line == 0
            || ranges_overlap_any(note.start_line, note.end_line.max(note.start_line), &detail.old_hunk_ranges);
        if hit {
            return Ok(PageStaleness::Direct {
                files: vec![note.file_path.clone()],
            });
        }
    }
    Ok(PageStaleness::Fresh)
}

/// 评估单页的 `Direct` / `Indirect` / `Touched` / `Fresh` 级别。
fn evaluate_page_staleness(
    repo_path: &Path,
    data_dir: &Path,
    base_commit_oid: &str,
    deps: &[WikiPageDep],
    diff: &CommitDiffSummary,
    indirect_cache: &mut HashMap<String, HashSet<String>>,
) -> PageStaleness {
    let mut direct_files: BTreeSet<String> = BTreeSet::new();
    let mut touched_files: BTreeSet<String> = BTreeSet::new();
    let mut cited_symbols: Vec<&str> = Vec::new();

    for dep in deps {
        if dep.dep_kind == WikiDepKind::CitedSymbol {
            cited_symbols.push(&dep.dep_key);
        }
        let Some(detail) = diff.by_base_path.get(&dep.file_path) else {
            continue;
        };
        match dep.dep_kind {
            WikiDepKind::CitedFile | WikiDepKind::CitedSymbol => {
                // 正文引文或符号定义：删除/重命名、整文件引用、或 base 行区间命中 diff hunk → Direct。
                let hit = detail.deleted_or_renamed
                    || dep.start_line == 0
                    || ranges_overlap_any(
                        dep.start_line,
                        dep.end_line.max(dep.start_line),
                        &detail.old_hunk_ranges,
                    );
                if hit {
                    direct_files.insert(dep.file_path.clone());
                } else {
                    touched_files.insert(dep.file_path.clone());
                }
            }
            WikiDepKind::OwnedFile => {
                // `owned_file` 仅在删/重命名或大幅改动时判 Direct；小改降级为 Touched 防误报。
                let is_major = detail.deleted_or_renamed
                    || (detail.changed_lines >= OWNED_FILE_MAJOR_CHANGED_LINES
                        && detail.old_total_lines > 0
                        && detail.changed_lines * 100
                            >= detail.old_total_lines * OWNED_FILE_MAJOR_RATIO_PERCENT);
                if is_major {
                    direct_files.insert(dep.file_path.clone());
                } else {
                    touched_files.insert(dep.file_path.clone());
                }
            }
        }
    }

    if !direct_files.is_empty() {
        return PageStaleness::Direct {
            files: direct_files.into_iter().collect(),
        };
    }

    // 规则 2：未触发 Direct 时，利用页面自身的 base 快照反查 1 跳受影响调用方（绝不建 HEAD 快照）。
    if !cited_symbols.is_empty() && !diff.changed_base_paths.is_empty() {
        let impacted = indirect_cache
            .entry(base_commit_oid.to_string())
            .or_insert_with(|| {
                load_base_snapshot_impacted_symbols(
                    data_dir,
                    repo_path,
                    base_commit_oid,
                    &diff.changed_base_paths,
                )
            });
        let hit_symbols: Vec<String> = cited_symbols
            .into_iter()
            .filter(|sym| impacted.contains(*sym))
            .map(str::to_string)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(5)
            .collect();
        if !hit_symbols.is_empty() {
            return PageStaleness::Indirect {
                symbols: hit_symbols,
            };
        }
    }

    if !touched_files.is_empty() {
        return PageStaleness::Touched {
            files: touched_files.into_iter().collect(),
        };
    }

    PageStaleness::Fresh
}

/// 查询页面自身 `base_commit_oid` 已存在的快照索引，提取变更文件符号及 1 跳入边调用方集合。
/// 快照文件不存在或损坏时静默返回空集（安全降级，绝不重建）。
fn load_base_snapshot_impacted_symbols(
    data_dir: &Path,
    repo_path: &Path,
    base_commit_oid: &str,
    changed_base_paths: &[String],
) -> HashSet<String> {
    let Some((db_path, _guard)) = existing_commit_snapshot(data_dir, repo_path, base_commit_oid) else {
        return HashSet::new();
    };
    let Ok(report) = impacted_symbols_for_files(&db_path, changed_base_paths, 1) else {
        return HashSet::new();
    };
    let mut set = HashSet::new();
    for sym in report.impacted_symbols {
        set.insert(sym.qualified_name);
    }
    for caller in report.callers {
        set.insert(caller.qualified_name);
    }
    set
}

fn get_or_compute_diff<'a>(
    cache: &'a mut HashMap<String, Option<CommitDiffSummary>>,
    repo: &Repository,
    base_commit_oid: &str,
    head_tree: &git2::Tree<'_>,
) -> Option<&'a CommitDiffSummary> {
    if !cache.contains_key(base_commit_oid) {
        let computed = compute_commit_diff_summary(repo, base_commit_oid, head_tree, None);
        cache.insert(base_commit_oid.to_string(), computed);
    }
    cache.get(base_commit_oid).and_then(Option::as_ref)
}

fn compute_commit_diff_summary(
    repo: &Repository,
    base_commit_oid: &str,
    head_tree: &git2::Tree<'_>,
    target_path: Option<&str>,
) -> Option<CommitDiffSummary> {
    let oid = crate::git::object_id::full_oid(repo.object_format(), base_commit_oid).ok()?;
    let base_commit = repo.find_commit(oid).ok()?;
    let base_tree = base_commit.tree().ok()?;

    let mut diff_opts = DiffOptions::new();
    // 与大字典的片段读取窗口一致，超过窗口的改动按整文件保守处理。
    diff_opts.context_lines(0).max_size(4 * 1024 * 1024);
    if let Some(path) = target_path {
        // 旧路径消失即可判为 Direct，重命名无需在全仓搜索新路径。文件名里的 [] 等按字面匹配。
        if path.is_empty() || path.contains('\0') {
            return None;
        }
        diff_opts.disable_pathspec_match(true).pathspec(path);
    }
    let mut diff = repo
        .diff_tree_to_tree(Some(&base_tree), Some(head_tree), Some(&mut diff_opts))
        .ok()?;
    if target_path.is_none() {
        let mut find_opts = DiffFindOptions::new();
        find_opts.renames(true).rename_threshold(50);
        let _ = diff.find_similar(Some(&mut find_opts));
    }

    let mut by_base_path: HashMap<String, BaseFileDiffDetail> = HashMap::new();
    let mut changed_base_paths = BTreeSet::new();

    for idx in 0..diff.deltas().len() {
        let Some(delta) = diff.get_delta(idx) else {
            continue;
        };
        let Some(old_path) = delta
            .old_file()
            .path()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
        else {
            continue;
        };
        if delta.status() == Delta::Added {
            continue;
        }
        changed_base_paths.insert(old_path.clone());

        let deleted_or_renamed = matches!(delta.status(), Delta::Deleted | Delta::Renamed);
        // 只有页面归属文件的大幅改动判定需要统计旧文件行数。
        let old_total_lines = if target_path.is_some() || deleted_or_renamed {
            0
        } else {
            repo.odb().ok().and_then(|odb| odb.read_header(delta.old_file().id()).ok())
                .filter(|(size, _)| *size as u64 <= crate::git::FULL_FILE_MAX_BYTES)
                .and_then(|_| repo.find_blob(delta.old_file().id()).ok())
                .map(|blob| count_lines_fast(blob.content()))
                .unwrap_or(0)
        };

        let mut old_hunk_ranges = Vec::new();
        let mut changed_lines = 0usize;
        if let Ok(Some(patch)) = Patch::from_diff(&diff, idx) {
            if let Ok((_, adds, dels)) = patch.line_stats() {
                changed_lines = adds + dels;
            }
            for hunk_idx in 0..patch.num_hunks() {
                if let Ok((hunk, _)) = patch.hunk(hunk_idx) {
                    let old_start = hunk.old_start();
                    let old_lines = hunk.old_lines();
                    if old_lines == 0 {
                        // 纯新增行：落在 old_start 与 old_start + 1 之间，标记该边界行以命中跨插入点的引文区间。
                        let anchor = old_start.max(1);
                        old_hunk_ranges.push((anchor, anchor.saturating_add(1)));
                    } else {
                        let start = old_start.max(1);
                        let end = start.saturating_add(old_lines.saturating_sub(1));
                        old_hunk_ranges.push((start, end));
                    }
                }
            }
        }

        // 二进制化、格式改变或无法提取 hunk 时，不能把已不同的 Blob 判为最新。
        if old_hunk_ranges.is_empty() && delta.old_file().id() != delta.new_file().id() {
            old_hunk_ranges.push((1, u32::MAX));
        }
        by_base_path.insert(
            old_path,
            BaseFileDiffDetail {
                deleted_or_renamed,
                changed_lines,
                old_total_lines,
                old_hunk_ranges,
            },
        );
    }

    Some(CommitDiffSummary {
        changed_base_paths: changed_base_paths.into_iter().collect(),
        by_base_path,
    })
}

fn count_tree_diff_files(
    repo: &Repository,
    old_tree: &git2::Tree<'_>,
    new_tree: &git2::Tree<'_>,
) -> usize {
    repo.diff_tree_to_tree(Some(old_tree), Some(new_tree), None)
        .map(|diff| diff.deltas().len())
        .unwrap_or(0)
}

fn compute_outline_drift(
    repo: &Repository,
    outline_tree: &git2::Tree<'_>,
    head_tree: &git2::Tree<'_>,
) -> Result<Option<OutlineDriftInfo>> {
    let mut old_top_dirs = HashSet::new();
    let mut old_code_count = 0usize;
    outline_tree.walk(git2::TreeWalkMode::PreOrder, |prefix, entry| {
        if entry.kind() == Some(git2::ObjectType::Blob)
            && let Ok(name) = entry.name()
        {
            let rel = format!("{prefix}{name}");
            if !is_vendor_or_generated_path(&rel) {
                old_code_count += 1;
                if let Some((top, _)) = rel.split_once('/') {
                    old_top_dirs.insert(top.to_string());
                }
            }
        }
        git2::TreeWalkResult::Ok
    })?;

    let diff = repo.diff_tree_to_tree(Some(outline_tree), Some(head_tree), None)?;
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut new_top_dirs = BTreeSet::new();

    for delta in diff.deltas() {
        match delta.status() {
            Delta::Added => {
                if let Some(path) = delta
                    .new_file()
                    .path()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    && !is_vendor_or_generated_path(&path)
                {
                    added += 1;
                    if let Some((top, _)) = path.split_once('/')
                        && !old_top_dirs.contains(top)
                    {
                        new_top_dirs.insert(top.to_string());
                    }
                }
            }
            Delta::Deleted => {
                if let Some(path) = delta
                    .old_file()
                    .path()
                    .map(|p| p.to_string_lossy().replace('\\', "/"))
                    && !is_vendor_or_generated_path(&path)
                {
                    removed += 1;
                }
            }
            _ => {}
        }
    }

    let total_structural = added + removed;
    let ratio_exceeded = total_structural >= OUTLINE_DRIFT_MIN_CHANGED_FILES
        && (old_code_count == 0
            || total_structural * 100 >= old_code_count * OUTLINE_DRIFT_MIN_RATIO_PERCENT);

    if ratio_exceeded || !new_top_dirs.is_empty() {
        Ok(Some(OutlineDriftInfo {
            added_code_files: added,
            removed_code_files: removed,
            new_top_dirs: new_top_dirs.into_iter().collect(),
        }))
    } else {
        Ok(None)
    }
}

/// 闭区间 `[a_start, a_end]` 与任一 hunk 闭区间 `[h_start, h_end]` 是否存在重叠。
pub(crate) fn ranges_overlap_any(a_start: u32, a_end: u32, hunks: &[(u32, u32)]) -> bool {
    hunks
        .iter()
        .any(|(h_start, h_end)| a_start <= *h_end && *h_start <= a_end)
}

fn count_lines_fast(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
    if bytes.ends_with(b"\n") {
        newlines
    } else {
        newlines + 1
    }
}

fn short_oid(oid: &str) -> &str {
    &oid[..oid.len().min(7)]
}

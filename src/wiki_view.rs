//! Code Wiki 探索式工作台 UI 与后台队列编排模块。
//!
//! 严格遵循项目架构边界：
//! - 每仓库展示与缓存态保存在 `RepoTabState.wiki`（切仓库/切模式零污染）；
//! - 活跃任务互斥表上提至进程级 `RepositoryView.active_wiki_jobs`（按 `repo_key` 索引），
//!   关闭仓库页签再重开自动挂接后台进度，不会触发重复批次或误自愈；
//! - 生成任务独占 `TaskKind::Wiki` 单线程池，读库/标脏/0 Token 符号聚焦/全维搜索走 `TaskKind::Short`。

#[path = "ui_resources/wiki_view_messages.rs"]
mod messages;
mod jobs;

pub(crate) use khaslana::wiki::workspace::WikiWorkspace as WikiLoadedPayload;
use khaslana::wiki::workspace::{
    WikiHead, WikiRevision, WikiSnapshot, authorize_symbol_wiki, load_wiki_workspace_data,
    workspace_changed,
};

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::ops::RangeInclusive;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    Context, FontWeight, IntoElement, KeyDownEvent, ListSizingBehavior, MouseButton, Window, div,
    point, prelude::*, px, uniform_list,
};
use khaslana::ai::ChatClient;
use khaslana::code_index::{
    DEFAULT_MAX_COMMIT_SNAPSHOTS, IndexProgress, prune_commit_snapshots,
};
use khaslana::language::{Language, TaskLanguages};
use khaslana::wiki::agent::{
    WIKI_QUEUE_MAX_CONSECUTIVE_FAILURES, WikiAgentEvent,
    generate_symbol_note, generate_wiki_page,
    is_rate_limit_error, plan_wiki_outline,
};
use khaslana::wiki::citations::{parse_source_uri, parse_symbol_uri, parse_wiki_uri};
use khaslana::wiki::cluster::build_cluster_graph;
use khaslana::wiki::export::export_wiki_markdown_site;
use khaslana::wiki::staleness::compute_repo_staleness;
use khaslana::wiki::store::{
    WikiPageSearchHit, WikiStore, clear_repo_wiki_data,
};
use khaslana::wiki::symbol_lens::{
    FileSymbolGroup, OmniSearchResults, SymbolLensModel, build_symbol_lens,
    search_wiki_omni,
};
use khaslana::wiki::{
    BranchMismatchInfo, ModuleCluster, OutlineDriftInfo, PageStaleness, RepoClusterGraph,
    WikiDepKind, WikiPageDep, WikiPageKind, WikiPageRecord, WikiPageStatus, WikiStateRecord,
    now_unix_millis,
};

use crate::markdown_view::{
    MdBlock, MdCopyHandler, MdHeadingBoundsTracker, MdLinkHandler, MdSearchHighlight,
    count_markdown_matches, extract_markdown_toc, parse_markdown_blocks, render_markdown_blocks,
    render_markdown_blocks_ex,
};
use crate::tasks::TaskKind;
use crate::ui::components::{
    SettingsButtonTone, dialog_actions, empty_state, floating_panel, icon_button,
    inline_error_bubble, linear_progress_bar, segmented_button, settings_command_button,
    settings_content_button, tooltip_text,
};
use crate::ui::icons::{ToolbarIcon, toolbar_icon_rotated, toolbar_icon_with_size};
use crate::ui::theme::{self as ui_theme, rgb};
use crate::ui_helpers::{ScrollbarMode, scrollable_frame_when, scrollable_uniform_frame};
use crate::{
    DialogState, FieldId, MAX_WIKI_LEFT_WIDTH, MAX_WIKI_RIGHT_WIDTH, MIN_WIKI_LEFT_WIDTH,
    MIN_WIKI_RIGHT_WIDTH, MainMode, RepoTabId, RepositoryView, ResizeTarget, SettingsCategory,
    UiEvent, send_ui_event,
};

fn wiki_error_text(err: khaslana::types::GitError) -> String {
    if let khaslana::types::GitError::Localized(message) = &err {
        let args: Vec<_> = message.args.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        khaslana::ui_i18n::encode(message.message, &args)
    } else {
        err.to_string()
    }
}

fn wiki_task_result<T>(task: impl FnOnce() -> khaslana::Result<T>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(task))
        .map_err(crate::tasks::panic_message)?
        .map_err(wiki_error_text)
}

const WIKI_NARROW_BREAKPOINT: f32 = 900.0;
const WIKI_RIGHT_TOC_BREAKPOINT: f32 = 1100.0;
/// 三栏布局下中间阅读面板的最小保底宽度（px），避免窄缩窗口时左右栏把正文压碎。
const MIN_WIKI_CENTER_WIDTH: f32 = 360.0;
const WIKI_SPLITTER_GAP: f32 = ui_theme::SPACE_2;

/// 响应式纯函数：根据当前内容区可用宽度计算左右栏本次绘制宽度（不改写用户保存的偏好值）。
pub(crate) fn resolve_wiki_column_widths(
    available_w: f32,
    left_pref: f32,
    right_pref: f32,
    show_right: bool,
) -> (f32, f32) {
    let left_clamped = left_pref.clamp(MIN_WIKI_LEFT_WIDTH, MAX_WIKI_LEFT_WIDTH);
    if !show_right {
        let max_left = (available_w - WIKI_SPLITTER_GAP - MIN_WIKI_CENTER_WIDTH)
            .max(MIN_WIKI_LEFT_WIDTH);
        return (left_clamped.min(max_left), 0.0);
    }
    let right_clamped = right_pref.clamp(MIN_WIKI_RIGHT_WIDTH, MAX_WIKI_RIGHT_WIDTH);
    let side_budget = (available_w - WIKI_SPLITTER_GAP * 2.0 - MIN_WIKI_CENTER_WIDTH)
        .max(MIN_WIKI_LEFT_WIDTH + MIN_WIKI_RIGHT_WIDTH);
    let total = left_clamped + right_clamped;
    if total <= side_budget {
        return (left_clamped, right_clamped);
    }
    // 空间吃紧时按超出各自最小宽度的可压缩余量等比回让，绝不跌破最小可读宽度。
    let excess = total - side_budget;
    let left_slack = (left_clamped - MIN_WIKI_LEFT_WIDTH).max(0.0);
    let right_slack = (right_clamped - MIN_WIKI_RIGHT_WIDTH).max(0.0);
    let total_slack = left_slack + right_slack;
    if total_slack <= f32::EPSILON {
        return (MIN_WIKI_LEFT_WIDTH, MIN_WIKI_RIGHT_WIDTH);
    }
    let shrink_ratio = (excess / total_slack).min(1.0);
    let left = (left_clamped - left_slack * shrink_ratio).max(MIN_WIKI_LEFT_WIDTH);
    let right = (right_clamped - right_slack * shrink_ratio).max(MIN_WIKI_RIGHT_WIDTH);
    (left, right)
}

fn compact_wiki_commands(viewport_width: f32) -> bool {
    viewport_width < 1180.0
}

/// 左侧双视角切换。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WikiLeftTab {
    #[default]
    Outline,
    Symbols,
}

/// 窄窗模式下的双段切换。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WikiNarrowTab {
    Nav,
    #[default]
    Doc,
}

/// 中栏当前展示的文档实体（宏观模块页 或 具体类/方法聚焦视图）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WikiActiveView {
    Module(String),
    Symbol(String),
}

impl Default for WikiActiveView {
    fn default() -> Self {
        Self::Module("overview".to_string())
    }
}

/// 进程级活跃 Wiki 任务状态（按 `repo_key` 存于 `RepositoryView`）。
#[derive(Clone, Debug)]
pub(crate) struct ActiveWikiJob {
    pub(crate) job_id: u64,
    pub(crate) maintenance: bool,
    pub(crate) current_target: String,
    pub(crate) done: usize,
    pub(crate) total: usize,
    pub(crate) phase_message: String,
    pub(crate) streaming_preview: String,
    pub(crate) cancel_flag: Arc<AtomicBool>,
    /// 后台闭包是否已实际获得 `TaskKind::Wiki` 线程开始执行（排队中为 `false`，支持秒级取消）。
    pub(crate) started: Arc<AtomicBool>,
}

/// 每仓库独立的 Wiki UI 与缓存态（存于 `RepoTabState`）。
#[derive(Clone, Debug, Default)]
pub(crate) struct WikiTabState {
    pub(crate) loaded: bool,
    pub(crate) loading: bool,
    pub(crate) loading_phase: String,
    pub(crate) loading_done: usize,
    pub(crate) loading_total: usize,
    pub(crate) load_generation: u64,
    pub(crate) staleness_generation: u64,
    pub(crate) head_commit_oid: String,
    pub(crate) current_branch: String,
    pub(crate) snapshot: Option<WikiSnapshot>,
    pub(crate) revision: Option<WikiRevision>,
    pub(crate) last_checked: Option<WikiRevision>,
    pub(crate) symbol_tree_generation: u64,
    symbol_rows: std::cell::OnceCell<Arc<Vec<WikiLeftVirtualRow>>>,
    pub(crate) has_symbol_notes: bool,
    pub(crate) state: Option<WikiStateRecord>,
    pub(crate) cluster_graph: Option<RepoClusterGraph>,
    pub(crate) pages: Vec<WikiPageRecord>,
    /// 仓库打开时轻量预载的 Wiki 章节目录摘要（不含正文），使尚未切入 Wiki Tab 时 `Ctrl+P` 也可瞬时检索。
    pub(crate) catalog_pages: Vec<WikiPageSearchHit>,
    pub(crate) symbol_tree: Vec<FileSymbolGroup>,
    pub(crate) collapsed_symbol_files: HashSet<String>,
    pub(crate) left_tab: WikiLeftTab,
    pub(crate) active_view: WikiActiveView,
    pub(crate) nav_history: Vec<WikiActiveView>,
    pub(crate) narrow_tab: WikiNarrowTab,
    /// 中间阅读区最大化（聚焦阅读模式）：隐藏左右两栏并放宽正文最大阅读宽度。
    pub(crate) reader_maximized: bool,
    pub(crate) symbol_lens: Option<SymbolLensModel>,
    pub(crate) symbol_lens_loading: bool,
    pub(crate) symbol_lens_request_id: u64,
    pub(crate) filter_stale_only: bool,
    pub(crate) staleness: HashMap<String, PageStaleness>,
    pub(crate) branch_mismatch: Option<BranchMismatchInfo>,
    pub(crate) outline_drift: Option<OutlineDriftInfo>,
    pub(crate) paused_for_git_op: bool,
    pub(crate) omni_open: bool,
    pub(crate) omni_loading: bool,
    pub(crate) omni_request_id: u64,
    pub(crate) omni_selected_index: usize,
    pub(crate) omni_results: OmniSearchResults,
    /// 文档阅读区页内查找状态（Ctrl+F）。
    pub(crate) find_open: bool,
    pub(crate) find_case_sensitive: bool,
    pub(crate) find_current: usize,
    pub(crate) find_total: usize,
    pub(crate) find_active_screen_y: Arc<Mutex<Option<(usize, f32)>>>,
    pub(crate) find_scroll_pending: bool,
    /// 按 `(target_id, content_hash)` 缓存已解析的 Markdown 块，避免每帧重复解析。
    pub(crate) markdown_cache: Option<(String, u64, Arc<Vec<MdBlock>>)>,
    /// 当前模块文档各顶层标题块的最近一帧绘制屏幕 Y 坐标（供右侧 TOC 点击精准滚动）。
    pub(crate) heading_screen_y: Arc<Mutex<HashMap<usize, f32>>>,
    /// 待打开的反查文件路径与可选光标行号（从分支浏览/工作区/历史/追溯切入且尚未加载完成时暂存）。
    pub(crate) pending_reverse_lookup: Option<(String, Option<u32>)>,
    pub(crate) error: Option<String>,
}

impl WikiTabState {
    fn current_wiki_jump_commit_oid(&self) -> String {
        match &self.active_view {
            WikiActiveView::Module(slug) => self
                .pages
                .iter()
                .find(|p| &p.slug == slug)
                .map(|p| p.base_commit_oid.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| self.head_commit_oid.clone()),
            WikiActiveView::Symbol(_) => self
                .symbol_lens
                .as_ref()
                .filter(|l| !matches!(l.ai_note_staleness, PageStaleness::BaseUnavailable { .. }))
                .and_then(|l| l.ai_note.as_ref())
                .map(|note| note.base_commit_oid.clone())
                .unwrap_or_default(),
        }
    }

    pub(crate) fn actionable_stale_count(&self) -> usize {
        self.staleness
            .values()
            .filter(|st| st.is_actionable_stale())
            .count()
    }

    pub(crate) fn pending_or_failed_count(&self) -> usize {
        self.pages
            .iter()
            .filter(|p| matches!(p.status, WikiPageStatus::Pending | WikiPageStatus::Failed))
            .count()
    }

    /// 任务取消、完成或异常退出后兜底自愈内存中残留的 `Generating` 状态，防止按钮锁死。
    pub(crate) fn recover_stuck_generating_in_memory(&mut self) {
        for page in &mut self.pages {
            if page.status == WikiPageStatus::Generating {
                page.status = if !page.markdown.trim().is_empty() {
                    WikiPageStatus::Ready
                } else {
                    WikiPageStatus::Pending
                };
            }
        }
    }

    pub(crate) fn omni_total_items(&self) -> usize {
        if self.omni_loading { return 0; }
        self.omni_results.symbols.len()
            + self.omni_results.pages.len()
            + self.omni_results.files.len()
    }

    pub(crate) fn accepts_load(&self, generation: u64) -> bool {
        self.loading && self.load_generation == generation
    }

    pub(crate) fn invalidate_workspace_load(&mut self) {
        self.loading = false;
        self.load_generation = self.load_generation.wrapping_add(1);
        self.staleness_generation = self.staleness_generation.wrapping_add(1);
    }

    pub(crate) fn invalidate_reads(&mut self) {
        self.invalidate_workspace_load();
        self.symbol_lens_request_id = self.symbol_lens_request_id.wrapping_add(1);
        self.omni_request_id = self.omni_request_id.wrapping_add(1);
        self.symbol_lens_loading = false;
        self.omni_loading = false;
        self.omni_open = false;
        self.last_checked = None;
    }

    pub(crate) fn invalidate_symbol_rows(&mut self) {
        self.symbol_rows.take();
        self.symbol_tree_generation = self.symbol_tree_generation.wrapping_add(1);
    }

    pub(crate) fn reset_after_clear(&mut self) {
        self.invalidate_reads();
        *self = Self {
            load_generation: self.load_generation,
            staleness_generation: self.staleness_generation,
            symbol_lens_request_id: self.symbol_lens_request_id,
            omni_request_id: self.omni_request_id,
            symbol_tree_generation: self.symbol_tree_generation.wrapping_add(1),
            ..Self::default()
        };
    }

    fn expand_symbol_file(&mut self, path: &str) {
        if self.collapsed_symbol_files.remove(path) {
            self.symbol_rows.take();
        }
    }

    fn ready_to_write(&self) -> bool {
        self.loaded && !self.loading && self.revision.is_some() && !self.paused_for_git_op
    }

    /// 取得或更新缓存后的 `Arc<Vec<MdBlock>>`。
    pub(crate) fn cached_blocks(&mut self, key: &str, markdown: &str) -> Arc<Vec<MdBlock>> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        markdown.hash(&mut hasher);
        let hash = hasher.finish();
        if let Some((cached_key, cached_hash, blocks)) = &self.markdown_cache
            && cached_key == key
            && *cached_hash == hash
        {
            return Arc::clone(blocks);
        }
        let parsed = Arc::new(parse_markdown_blocks(markdown));
        self.markdown_cache = Some((key.to_string(), hash, Arc::clone(&parsed)));
        parsed
    }
}

pub(crate) fn wiki_search_placeholder_message() -> khaslana::ui_i18n::UiMessage {
    messages::SEARCH_PLACEHOLDER
}

pub(crate) fn wiki_find_placeholder_message() -> khaslana::ui_i18n::UiMessage {
    messages::FIND_IN_PAGE_PLACEHOLDER
}

pub(crate) fn wiki_cleared_toast_message() -> khaslana::ui_i18n::UiMessage {
    messages::WIKI_CLEARED_TOAST
}

pub(crate) fn wiki_export_success_toast_message() -> khaslana::ui_i18n::UiMessage {
    messages::EXPORT_SUCCESS_TOAST
}

impl RepositoryView {
    /// 当前活动仓库对应的 `repo_key`（与 `wiki.db` 隔离键及进程级活跃任务表完全一致）。
    pub(crate) fn active_wiki_repo_key(&self) -> Option<String> {
        self.repo_path
            .as_ref()
            .map(|p| khaslana::wiki::normalize_repo_path_key(p))
    }

    /// 供导航栏判断是否在 Wiki 图标右上角显示过期提示点。
    pub(crate) fn wiki_has_actionable_stale(&self) -> bool {
        self.wiki.actionable_stale_count() > 0
    }

    /// 当前仓库是否存在正在运行的进程级 Wiki 任务。
    pub(crate) fn active_wiki_job(&self) -> Option<&ActiveWikiJob> {
        let key = self.active_wiki_repo_key()?;
        self.active_wiki_jobs.get(&key)
    }

    /// 进入 `MainMode::Wiki` 时确保数据已加载，并触发 0 Token 聚类/标脏检查。
    pub(crate) fn ensure_wiki_loaded(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        if self.wiki.loading {
            return;
        }
        if self.wiki.loaded && self.wiki.revision.is_some() && self.wiki.error.is_none() {
            self.schedule_wiki_staleness_refresh_if_exists(tab_id);
            return;
        }
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        let has_active_job = self.active_wiki_jobs.contains_key(&repo_key);
        self.wiki.load_generation = self.wiki.load_generation.wrapping_add(1);
        let generation = self.wiki.load_generation;
        self.wiki.loading = true;
        self.wiki.staleness_generation = self.wiki.staleness_generation.wrapping_add(1);
        self.wiki.loading_phase = khaslana::ui_i18n::encode(messages::LOADING_INDEX_AND_CLUSTER, &[]);
        self.wiki.loading_done = 0;
        self.wiki.loading_total = 0;
        self.wiki.error = None;

        let tx = self.tx.clone();
        let data_dir = khaslana::storage::active_data_dir();
        self.tasks.spawn(TaskKind::Short, move || {
            let tx_prog = tx.clone();
            let rk_prog = repo_key.clone();
            let result = wiki_task_result(|| load_wiki_workspace_data(
                &repo_path,
                data_dir.as_deref(),
                has_active_job,
                move |progress: IndexProgress| {
                    send_ui_event(
                        &tx_prog,
                        UiEvent::WikiLoadProgress {
                            tab_id,
                            repo_key: rk_prog.clone(),
                            generation,
                            message: progress.message,
                            done: progress.done,
                            total: progress.total,
                        },
                    );
                },
            ));
            match result {
                Ok(payload) => send_ui_event(
                    &tx,
                    UiEvent::WikiLoaded {
                        tab_id,
                        repo_key,
                        generation,
                        payload: Box::new(payload),
                    },
                ),
                Err(err) => send_ui_event(
                    &tx,
                    UiEvent::WikiLoadFailed {
                        tab_id,
                        repo_key,
                        generation,
                        error: err,
                    },
                ),
            }
        });
    }

    /// 仓库刷新后轻量刷新 Wiki 标脏状态（仅在 `wiki.db` 已存在时运行，带代际序号防乱序覆盖）。
    pub(crate) fn schedule_wiki_staleness_refresh_if_exists(&mut self, tab_id: RepoTabId) {
        let Some((repo_path, generation, checked, loaded)) =
            self.tabs.iter_mut().find(|t| t.id == tab_id).and_then(|t| {
                let path = t.repo_path.clone()?;
                t.wiki.staleness_generation = t.wiki.staleness_generation.wrapping_add(1);
                Some((path, t.wiki.staleness_generation, t.wiki.last_checked.clone(), t.wiki.loaded))
            })
        else {
            return;
        };
        let Some(data_dir) = khaslana::storage::active_data_dir() else {
            return;
        };
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        if self.active_wiki_jobs.contains_key(&repo_key) { return; }
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let Ok(store) = WikiStore::open_if_exists(&data_dir, &repo_path) else { return };
            if store.is_none() && !loaded && checked.is_none() { return; }
            let Ok(revision) = WikiRevision::read(&repo_path, store.as_ref()) else { return };
            if checked.as_ref() == Some(&revision) { return; }
            let (report, catalog_pages) = if let Some(store) = store {
                let Ok(Some(state)) = store.load_state() else { return };
                let (Ok(pages), Ok(deps), Ok(catalog)) =
                    (store.load_pages(), store.load_all_deps(), store.load_page_catalog())
                else { return };
                let Ok(report) = compute_repo_staleness(&repo_path, &data_dir, &state, &pages, &deps)
                else { return };
                (report, catalog)
            } else {
                (Default::default(), Vec::new())
            };
            send_ui_event(&tx, UiEvent::WikiStalenessUpdated {
                tab_id, repo_key, generation, revision, report: Box::new(report), catalog_pages,
            });
        });
    }

    /// 从工作区 Diff、历史文件右键、追溯（Blame）顶栏或分支浏览反查切入 Code Wiki。
    /// 若携带 1-based 行号则优先定位包围该行的最内层符号聚焦视图，否则定位所属模块文档或文件首符号。
    pub(crate) fn open_wiki_from_file(&mut self, file_path: String, focus_line: Option<u32>) {
        if self.is_remote_workspace() {
            self.remote_unsupported();
            return;
        }
        self.close_popups();
        self.browse.return_mode = None;
        self.main_mode = MainMode::Wiki;
        self.wiki.narrow_tab = WikiNarrowTab::Doc;
        if self.wiki.loaded && self.wiki.revision.is_some() && !self.wiki.loading {
            self.apply_wiki_reverse_lookup(file_path, focus_line);
        } else {
            self.wiki.pending_reverse_lookup = Some((file_path, focus_line));
            self.ensure_wiki_loaded();
        }
    }

    /// 从分支浏览「在 Wiki 中解读」反查切入（复用 `open_wiki_from_file`）。
    pub(crate) fn open_wiki_from_browse(&mut self, file_path: String, focus_line: Option<u32>) {
        self.open_wiki_from_file(file_path, focus_line);
    }

    pub(crate) fn apply_wiki_reverse_lookup(&mut self, file_path: String, focus_line: Option<u32>) {
        let rel = file_path.replace('\\', "/");

        // 1. 若带有代码光标行号，实时在快照或符号树中定位包含该行的最内层符号（最小行跨度）。
        if let Some(line) = focus_line {
            let file_syms = self.wiki.symbol_tree.iter()
                .find(|group| group.file_path == rel)
                .map(|group| &group.symbols);
            if let Some(syms) = file_syms
                && let Some(hit) = syms
                    .into_iter()
                    .filter(|s| s.start_line > 0 && s.start_line <= line && line <= s.end_line.max(s.start_line))
                    .min_by_key(|s| s.end_line.saturating_sub(s.start_line))
            {
                let qualified_name = hit.qualified_name.clone();
                self.wiki.expand_symbol_file(&rel);
                self.wiki_open_symbol_lens(qualified_name, true);
                return;
            }
        }

        // 2. 查找归属该文件的模块文档页（覆盖 owned_files 与聚类全量文件映射）。
        let owner_slug = self
            .wiki
            .pages
            .iter()
            .find(|p| p.owned_files.iter().any(|f| f == &rel))
            .map(|p| p.slug.clone())
            .or_else(|| {
                let cid = self
                    .wiki
                    .cluster_graph
                    .as_ref()?
                    .clusters
                    .iter()
                    .find(|c| c.all_files.iter().any(|f| f == &rel))?
                    .id
                    .clone();
                self.wiki
                    .pages
                    .iter()
                    .find(|p| p.cluster_ids.iter().any(|id| id == &cid))
                    .map(|p| p.slug.clone())
            });
        if let Some(slug) = owner_slug {
            self.wiki_open_module_page(slug, true);
            return;
        }

        // 3. 未规划模块页或文件未入模块时，回退打开该文件首个核心符号的 0 Token Symbol Lens。
        if let Some(first_sym) = self
            .wiki
            .symbol_tree
            .iter()
            .find(|g| g.file_path == rel)
            .and_then(|g| g.symbols.first())
            .map(|s| s.qualified_name.clone())
        {
            self.wiki.expand_symbol_file(&rel);
            self.wiki_open_symbol_lens(first_sym, true);
        }
    }

    /// 切换左栏选中模块文档页，作废在途符号请求并重置主阅读区滚动位置。
    pub(crate) fn wiki_open_module_page(&mut self, slug: String, push_history: bool) {
        let next = WikiActiveView::Module(slug);
        if push_history && self.wiki.active_view != next {
            let prev = self.wiki.active_view.clone();
            self.wiki.nav_history.push(prev);
        }
        self.wiki.pending_reverse_lookup = None;
        self.wiki.active_view = next;
        self.wiki.left_tab = WikiLeftTab::Outline;
        self.wiki.narrow_tab = WikiNarrowTab::Doc;
        self.wiki.omni_open = false;
        self.wiki.symbol_lens_loading = false;
        self.wiki.symbol_lens_request_id = self.wiki.symbol_lens_request_id.wrapping_add(1);
        if let Ok(mut guard) = self.wiki.heading_screen_y.lock() {
            guard.clear();
        }
        self.scroll_handle("wiki-content-scroll")
            .set_offset(point(px(0.0), px(0.0)));
        if self.wiki.find_open {
            self.refresh_wiki_find(false);
        }
    }

    /// 打开指定符号的 0 Token Symbol Wiki Lens（不触发外部 AI，未授权外发时也可用）。
    pub(crate) fn wiki_open_symbol_lens(&mut self, qualified_name: String, push_history: bool) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        let Some(snapshot) = self.wiki.snapshot.clone() else {
            return;
        };
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        let next = WikiActiveView::Symbol(qualified_name.clone());
        if push_history && self.wiki.active_view != next {
            let prev = self.wiki.active_view.clone();
            self.wiki.nav_history.push(prev);
        }
        self.wiki.pending_reverse_lookup = None;
        self.wiki.active_view = next;
        self.wiki.left_tab = WikiLeftTab::Symbols;
        self.wiki.narrow_tab = WikiNarrowTab::Doc;
        self.wiki.omni_open = false;
        self.wiki.symbol_lens_loading = true;
        self.wiki.symbol_lens_request_id = self.wiki.symbol_lens_request_id.wrapping_add(1);
        let request_id = self.wiki.symbol_lens_request_id;
        self.wiki.symbol_lens = None;
        let data_dir = khaslana::storage::active_data_dir();
        let tx = self.tx.clone();
        self.scroll_handle("wiki-content-scroll")
            .set_offset(point(px(0.0), px(0.0)));

        self.tasks.spawn(TaskKind::Short, move || {
            let result = wiki_task_result(|| {
                let store = data_dir.as_deref().map(|dir| WikiStore::open_if_exists(dir, &repo_path))
                    .transpose()?.flatten();
                build_symbol_lens(&repo_path, &snapshot.commit_oid, &snapshot.db_path, store.as_ref(), &qualified_name)
            });
            send_ui_event(
                &tx,
                UiEvent::WikiSymbolLensLoaded {
                    tab_id,
                    repo_key,
                    request_id,
                    qualified_name,
                    result: result.map(Box::new),
                },
            );
        });
    }

    /// 返回上一级漫游历史（模块 ↔ 符号 ↔ 上下游符号）。
    pub(crate) fn wiki_navigate_back(&mut self) {
        let Some(prev) = self.wiki.nav_history.pop() else {
            return;
        };
        match prev {
            WikiActiveView::Module(slug) => self.wiki_open_module_page(slug, false),
            WikiActiveView::Symbol(qn) => self.wiki_open_symbol_lens(qn, false),
        }
    }

    /// 监听顶部全维搜索输入框变化，实时触发本地 0 Token 三路分组检索。
    pub(crate) fn on_wiki_search_changed(&mut self) {
        // 先无条件递增请求序号，确保清空输入时作废仍在后台运行的旧查询。
        self.wiki.omni_request_id = self.wiki.omni_request_id.wrapping_add(1);
        let request_id = self.wiki.omni_request_id;
        let query = self.wiki_search.value.trim().to_string();
        if query.is_empty() {
            self.wiki.omni_open = false;
            self.wiki.omni_loading = false;
            self.wiki.omni_selected_index = 0;
            self.wiki.omni_results = OmniSearchResults::default();
            return;
        }
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        self.wiki.omni_open = true;
        self.wiki.omni_loading = true;
        self.wiki.omni_results = OmniSearchResults::default();
        self.wiki.omni_selected_index = 0;
        let snapshot = self.wiki.snapshot.clone();
        let data_dir = khaslana::storage::active_data_dir();
        let tx = self.tx.clone();

        self.tasks.spawn(TaskKind::Short, move || {
            let results = wiki_task_result(|| {
                let store = data_dir.as_deref().map(|dir| WikiStore::open_if_exists(dir, &repo_path))
                    .transpose()?.flatten();
                search_wiki_omni(snapshot.as_ref().map(|s| s.db_path.as_path()), store.as_ref(), &query, 8)
            }).unwrap_or_default();
            send_ui_event(
                &tx,
                UiEvent::WikiOmniSearchLoaded {
                    tab_id,
                    repo_key,
                    request_id,
                    results: Box::new(results),
                },
            );
        });
    }

    /// 全维搜索下拉的上下方向键循环移动选中项。
    pub(crate) fn wiki_move_omni_selection(&mut self, down: bool) {
        let total = self.wiki.omni_total_items();
        if total == 0 {
            self.wiki.omni_selected_index = 0;
            return;
        }
        let cur = self.wiki.omni_selected_index.min(total - 1);
        self.wiki.omni_selected_index = if down {
            (cur + 1) % total
        } else if cur == 0 {
            total - 1
        } else {
            cur - 1
        };
    }

    /// 全维搜索按 Enter 激活当前高亮结果项（符号 → Symbol Lens；章节 → 模块文档；文件 → 首符号或模块）。
    pub(crate) fn wiki_confirm_omni_selection(&mut self) {
        if !self.wiki.omni_open || self.wiki.omni_loading {
            return;
        }
        let total = self.wiki.omni_total_items();
        if total == 0 {
            return;
        }
        let idx = self.wiki.omni_selected_index.min(total - 1);
        let syms_len = self.wiki.omni_results.symbols.len();
        let pages_len = self.wiki.omni_results.pages.len();
        if idx < syms_len {
            let qn = self.wiki.omni_results.symbols[idx].hit.qualified_name.clone();
            self.wiki_open_symbol_lens(qn, true);
        } else if idx < syms_len + pages_len {
            let slug = self.wiki.omni_results.pages[idx - syms_len].slug.clone();
            self.wiki_open_module_page(slug, true);
        } else if let Some(file_hit) = self
            .wiki
            .omni_results
            .files
            .get(idx - syms_len - pages_len)
            .cloned()
        {
            if let Some(qn) = file_hit.first_symbol_qn {
                self.wiki_open_symbol_lens(qn, true);
            } else if let Some(slug) = file_hit.module_slug {
                self.wiki_open_module_page(slug, true);
            }
        }
    }

    pub(crate) fn wiki_sync_to_current_branch(&mut self) {
        self.start_wiki_maintenance(false);
    }

    pub(crate) fn wiki_clear_repo_data(&mut self) {
        self.start_wiki_maintenance(true);
    }

    /// 导出当前仓库的整站 Code Wiki 为离线 Markdown 目录（含 README 导航、Mermaid 模块依赖图与重写后的相对链接）。
    pub(crate) fn wiki_export_markdown(&mut self) {
        let Some(tab_id) = self.active_tab_id() else {
            return;
        };
        let Some(repo_path) = self.repo_path.clone() else {
            return;
        };
        let Some(data_dir) = khaslana::storage::active_data_dir() else {
            return;
        };
        let Some(output_dir) = rfd::FileDialog::new()
            .set_title(khaslana::ui_i18n::text(messages::EXPORT_FOLDER_TITLE))
            .pick_folder()
        else {
            return;
        };
        let repo_key = khaslana::wiki::normalize_repo_path_key(&repo_path);
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Short, move || {
            let result = wiki_task_result(|| export_wiki_markdown_site(&repo_path, &data_dir, &output_dir));
            send_ui_event(
                &tx,
                UiEvent::WikiExported {
                    tab_id,
                    repo_key,
                    result,
                },
            );
        });
    }

    /// 打开并聚焦 Code Wiki 阅读区页内查找栏（Ctrl+F）。
    pub(crate) fn open_wiki_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.wiki.find_open = true;
        self.wiki.omni_open = false;
        self.wiki.narrow_tab = WikiNarrowTab::Doc;
        self.refresh_wiki_find(true);
        window.focus(&self.wiki_find.focus, cx);
        cx.notify();
    }

    /// 切换页内查找栏开关（顶栏放大镜按钮使用）。
    pub(crate) fn toggle_wiki_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wiki.find_open {
            self.close_wiki_find();
            cx.notify();
        } else {
            self.open_wiki_find(window, cx);
        }
    }

    /// 关闭页内查找栏并清空高亮计数。
    pub(crate) fn close_wiki_find(&mut self) {
        self.wiki.find_open = false;
        self.wiki.find_current = 0;
        self.wiki.find_total = 0;
        self.wiki.find_scroll_pending = false;
        if let Ok(mut guard) = self.wiki.find_active_screen_y.lock() {
            *guard = None;
        }
    }

    /// 切换页内查找大小写敏感开关。
    pub(crate) fn toggle_wiki_find_case(&mut self) {
        self.wiki.find_case_sensitive = !self.wiki.find_case_sensitive;
        self.refresh_wiki_find(true);
    }

    /// 重新统计当前阅读视图正文中的页内查找总命中数。
    pub(crate) fn refresh_wiki_find(&mut self, jump_to_match: bool) {
        let query = self.wiki_find.value.clone();
        if !self.wiki.find_open || query.is_empty() {
            self.wiki.find_total = 0;
            self.wiki.find_current = 0;
            self.wiki.find_scroll_pending = false;
            return;
        }
        let total = self
            .current_wiki_markdown_blocks()
            .map(|blocks| count_markdown_matches(&blocks, &query, self.wiki.find_case_sensitive))
            .unwrap_or(0);
        self.wiki.find_total = total;
        if total == 0 {
            self.wiki.find_current = 0;
            self.wiki.find_scroll_pending = false;
        } else {
            if self.wiki.find_current >= total {
                self.wiki.find_current = 0;
            }
            if jump_to_match {
                self.wiki.find_scroll_pending = true;
            }
        }
    }

    /// 在当前页内查找命中项之间循环跳转（`Enter` / `Shift+Enter` / `F3` / `Shift+F3`）。
    pub(crate) fn navigate_wiki_find(&mut self, forward: bool) {
        if !self.wiki.find_open {
            return;
        }
        if self.wiki.find_total == 0 {
            self.refresh_wiki_find(true);
            if self.wiki.find_total == 0 {
                return;
            }
        }
        let total = self.wiki.find_total;
        self.wiki.find_current = if forward {
            (self.wiki.find_current + 1) % total
        } else if self.wiki.find_current == 0 {
            total - 1
        } else {
            self.wiki.find_current - 1
        };
        self.wiki.find_scroll_pending = true;
    }

    fn current_wiki_markdown_blocks(&mut self) -> Option<Arc<Vec<MdBlock>>> {
        match self.wiki.active_view.clone() {
            WikiActiveView::Module(slug) => {
                let page = self
                    .wiki
                    .pages
                    .iter()
                    .find(|p| p.slug == slug)
                    .or_else(|| self.wiki.pages.first())
                    .cloned()?;
                if page.markdown.trim().is_empty() {
                    return None;
                }
                Some(self.wiki.cached_blocks(&page.slug, &page.markdown))
            }
            WikiActiveView::Symbol(_) => {
                let note = self.wiki.symbol_lens.as_ref()?.ai_note.as_ref()?.clone();
                if note.markdown.trim().is_empty() {
                    return None;
                }
                Some(
                    self.wiki
                        .cached_blocks(&format!("sym:{}", note.qualified_name), &note.markdown),
                )
            }
        }
    }

    fn wiki_markdown_search_highlight(&self) -> Option<MdSearchHighlight> {
        if !self.wiki.find_open || self.wiki_find.value.is_empty() {
            return None;
        }
        let active_y = Arc::clone(&self.wiki.find_active_screen_y);
        Some(MdSearchHighlight {
            query: self.wiki_find.value.clone(),
            case_sensitive: self.wiki.find_case_sensitive,
            active_match: self.wiki.find_current,
            on_match_paint: Arc::new(move |idx, bounds| {
                if let Ok(mut guard) = active_y.lock() {
                    *guard = Some((idx, f32::from(bounds.origin.y)));
                }
            }),
        })
    }

    fn wiki_code_copy_handler(&self, cx: &mut Context<Self>) -> MdCopyHandler {
        let entity = cx.entity().downgrade();
        Arc::new(move |app: &mut gpui::App| {
            let _ = entity.update(app, |this, cx| {
                this.status = khaslana::ui_i18n::encode(messages::CODE_COPIED, &[]);
                cx.notify();
            });
        })
    }

    fn wiki_scroll_to_active_find_match(&self) {
        let painted = self
            .wiki
            .find_active_screen_y
            .lock()
            .ok()
            .and_then(|guard| *guard);
        let Some((idx, screen_y)) = painted else {
            return;
        };
        if idx != self.wiki.find_current {
            return;
        }
        let handle = self.scroll_handle("wiki-content-scroll");
        let viewport_top: f32 = handle.bounds().origin.y.into();
        let viewport_h: f32 = handle.bounds().size.height.into();
        let cur_offset_y: f32 = handle.offset().y.into();
        let max_offset_y: f32 = handle.max_offset().y.into();
        // 目标命中行在滚动内容中的静态坐标，尽量将其定位到阅读视口偏上 1/3 处。
        let content_y = (screen_y - viewport_top - cur_offset_y - viewport_h * 0.25).max(0.0);
        let target = content_y.min(max_offset_y.max(0.0));
        handle.set_offset(point(px(0.0), px(-target)));
    }

    /// 统一处理 Markdown 正文或证据按钮中的内部协议链接。
    pub(crate) fn wiki_handle_uri(&mut self, uri: &str) {
        if let Some(slug) = parse_wiki_uri(uri) {
            // 站内链接在渲染/点击时动态核对大纲存在性，防止大纲更新后误跳死链。
            if self.wiki.pages.iter().any(|p| p.slug == slug) {
                self.wiki_open_module_page(slug, true);
            }
            return;
        }
        if let Some(sym) = parse_symbol_uri(uri) {
            self.wiki_open_symbol_lens(sym, true);
            return;
        }
        if let Some(parsed) = parse_source_uri(uri) {
            let commit_oid = self.wiki.current_wiki_jump_commit_oid();
            if commit_oid.is_empty() {
                return;
            }
            let lines = parsed.start_line.map(|s| {
                let e = parsed.end_line.unwrap_or(s).max(s);
                (s as usize)..=(e as usize)
            });
            self.open_browse_from_wiki(commit_oid, parsed.file_path, lines);
        }
    }

    /// 方案 A 源码跳转：覆盖当前 tab 浏览态，强制 `Tree + Content`，定位高亮目标行并设 `return_mode = Some(MainMode::Wiki)`。
    pub(crate) fn open_browse_from_wiki(
        &mut self,
        commit_oid: String,
        rel_path: String,
        highlight_lines: Option<RangeInclusive<usize>>,
    ) {
        let branch = self
            .wiki
            .state
            .as_ref()
            .map(|s| s.branch_name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.wiki.current_branch.clone());
        let short = commit_oid.get(..7).unwrap_or(&commit_oid);
        let display_name = khaslana::ui_i18n::format(
            crate::browse_view::browse_wiki_snapshot_display_message(),
            &[("branch", &branch), ("oid", short)],
        );
        self.open_browse_commit_snapshot(
            commit_oid,
            display_name,
            PathBuf::from(rel_path),
            highlight_lines,
            Some(MainMode::Wiki),
        );
    }

    // =========================================================================
    // 渲染层：探索式三栏 Code Wiki 工作台
    // =========================================================================

    pub(crate) fn render_wiki_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if self.repo_path.is_none() {
            return floating_panel()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(empty_state(
                    khaslana::ui_i18n::text(messages::TITLE),
                    khaslana::ui_i18n::text(messages::OPEN_REPO_FIRST),
                ))
                .into_any_element();
        }

        let viewport_w: f32 = window.viewport_size().width.into();
        let is_narrow = viewport_w < WIKI_NARROW_BREAKPOINT;
        let reader_maximized = self.wiki.reader_maximized;
        let allow_right_toc = !is_narrow
            && !reader_maximized
            && viewport_w >= WIKI_RIGHT_TOC_BREAKPOINT
            && !self.wiki.pages.is_empty()
            && matches!(self.wiki.active_view, WikiActiveView::Module(_))
            && self.wiki.state.as_ref().is_some_and(|s| s.ai_authorized);

        let top_bar = self.render_wiki_top_bar(window, compact_wiki_commands(viewport_w), cx);
        let banners = self.render_wiki_banners(cx);

        let body: gpui::AnyElement = if self.wiki.loading && !self.wiki.loaded {
            let phase_text = if self.wiki.loading_phase.is_empty() {
                khaslana::ui_i18n::text(messages::LOADING_INDEX_AND_CLUSTER).to_string()
            } else {
                khaslana::ui_i18n::resolve(&self.wiki.loading_phase)
            };
            let progress = (self.wiki.loading_total > 0)
                .then_some((self.wiki.loading_done, self.wiki.loading_total));
            floating_panel()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .items_center()
                .justify_center()
                .p(px(ui_theme::SPACE_6))
                .child(wiki_inline_loading_card(phase_text, progress))
                .into_any_element()
        } else if reader_maximized {
            // 聚焦阅读模式：隐藏左右栏及拖拽分割线，中间阅读面板全宽铺满。
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(self.render_wiki_center_pane(window, false, cx))
                .into_any_element()
        } else if is_narrow {
            let narrow_bar = div()
                .flex()
                .flex_none()
                .gap(px(ui_theme::SPACE_1))
                .child(
                    segmented_button(
                        "wiki-narrow-nav".into(),
                        self.wiki.narrow_tab == WikiNarrowTab::Nav,
                        true,
                    )
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wiki.narrow_tab = WikiNarrowTab::Nav;
                        cx.notify();
                    }))
                    .child(khaslana::ui_i18n::text(messages::NARROW_TAB_NAV)),
                )
                .child(
                    segmented_button(
                        "wiki-narrow-doc".into(),
                        self.wiki.narrow_tab == WikiNarrowTab::Doc,
                        true,
                    )
                    .flex_1()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.wiki.narrow_tab = WikiNarrowTab::Doc;
                        cx.notify();
                    }))
                    .child(khaslana::ui_i18n::text(messages::NARROW_TAB_DOC)),
                );
            let active_pane = match self.wiki.narrow_tab {
                WikiNarrowTab::Nav => self.render_wiki_left_pane(None, cx).into_any_element(),
                WikiNarrowTab::Doc => {
                    self.render_wiki_center_pane(window, true, cx).into_any_element()
                }
            };
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .gap(px(ui_theme::SPACE_2))
                .child(narrow_bar)
                .child(active_pane)
                .into_any_element()
        } else {
            let available_w = (viewport_w - 96.0).max(0.0);
            let (left_w, right_w) = resolve_wiki_column_widths(
                available_w,
                self.wiki_left_width,
                self.wiki_right_width,
                allow_right_toc,
            );
            let right_pane =
                allow_right_toc.then(|| self.render_wiki_right_toc_pane(right_w, cx)).flatten();
            // 若右栏无实际内容被隐藏，重新按两栏模式释放左栏可用宽度。
            let effective_left_w = if right_pane.is_some() {
                left_w
            } else {
                resolve_wiki_column_widths(available_w, self.wiki_left_width, 0.0, false).0
            };
            let left = self.render_wiki_left_pane(Some(effective_left_w), cx);
            let center = self.render_wiki_center_pane(window, false, cx);
            div()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(left)
                .child(self.render_column_splitter(ResizeTarget::WikiLeft, cx))
                .child(center)
                .when_some(right_pane, |this, pane| {
                    this.child(self.render_column_splitter(ResizeTarget::WikiRight, cx))
                        .child(pane)
                })
                .into_any_element()
        };

        // 若本帧触发了页内查找跳转，等本帧 paint 记录完激活匹配行坐标后在下一帧前立即滚动定位。
        if self.wiki.find_scroll_pending {
            self.wiki.find_scroll_pending = false;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |_window, app| {
                let _ = entity.update(app, |this, cx| {
                    this.wiki_scroll_to_active_find_match();
                    cx.notify();
                });
            });
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .relative()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .gap(px(ui_theme::SPACE_2))
            .child(top_bar)
            .when_some(banners, |this, b| this.child(b))
            .child(body)
            .when(self.wiki.omni_open, |this| {
                this.child(
                    div()
                        .id("wiki-omni-backdrop")
                        .absolute()
                        .top(px(48.0))
                        .left(px(0.0))
                        .right(px(0.0))
                        .bottom(px(0.0))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.wiki.omni_open = false;
                                cx.notify();
                            }),
                        ),
                )
                .child(self.render_wiki_omni_dropdown(cx))
            })
            .into_any_element()
    }

    fn render_wiki_top_bar(
        &self,
        window: &Window,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let active_job = self.active_wiki_job();
        let stale_count = self.wiki.actionable_stale_count();
        let pending_count = self.wiki.pending_or_failed_count();
        let authorized = self.wiki.state.as_ref().is_some_and(|s| s.ai_authorized);
        let branch = self.wiki.current_branch.as_str();
        let short_oid = self
            .wiki
            .head_commit_oid
            .get(..7)
            .unwrap_or(&self.wiki.head_commit_oid);
        let snap_tag = if short_oid.is_empty() {
            branch.to_string()
        } else {
            format!("{branch} @ {short_oid}")
        };
        let can_ai_replan = self.ai_settings.is_usable() && self.wiki.ready_to_write();
        let can_ai_pages = can_ai_replan && self.wiki.branch_mismatch.is_none();
        let can_clear = self.wiki.state.is_some() || self.wiki.has_symbol_notes;
        let has_exportable_docs = self
            .wiki
            .pages
            .iter()
            .any(|p| p.status == WikiPageStatus::Ready && !p.markdown.trim().is_empty())
            || self.wiki.has_symbol_notes;

        floating_panel()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(ui_theme::SPACE_2))
            .px(px(ui_theme::SPACE_3))
            .py(px(ui_theme::SPACE_2))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .items_center()
                    .gap(px(ui_theme::SPACE_2))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(ui_theme::TYPE_TITLE))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(khaslana::ui_i18n::text(messages::TITLE)),
                    )
                    .when(!is_narrow && !snap_tag.is_empty() && snap_tag.chars().count() <= 30, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(ui_theme::RADIUS_PILL))
                                .bg(rgb(ui_theme::SURFACE_SUNKEN))
                                .border_1()
                                .border_color(rgb(ui_theme::BORDER_MUTED))
                                .font_family("Consolas")
                                .text_size(px(ui_theme::TYPE_META))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .child(snap_tag),
                        )
                    })
                    // 全维搜索框（复用 Kit Input，保留 IME 组字并支持 ↑/↓/Enter/Esc 键盘导航）。
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(120.0))
                            .max_w(px(360.0))
                            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                if this.kit_field_has_ime_composition(
                                    FieldId::WikiSearch,
                                    window,
                                    cx,
                                ) {
                                    return;
                                }
                                let key = event.keystroke.key.as_str();
                                if key == "escape" && this.wiki.omni_open {
                                    this.wiki.omni_open = false;
                                    cx.stop_propagation();
                                    cx.notify();
                                    return;
                                }
                                if !this.wiki_search.focus.is_focused(window) || !this.wiki.omni_open {
                                    return;
                                }
                                if matches!(key, "up" | "down" | "enter")
                                    && !event.keystroke.modifiers.control
                                    && !event.keystroke.modifiers.alt
                                    && !event.keystroke.modifiers.platform
                                {
                                    if key == "enter" {
                                        this.wiki_confirm_omni_selection();
                                    } else {
                                        this.wiki_move_omni_selection(key == "down");
                                    }
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            }))
                            .child(self.input(FieldId::WikiSearch, true, window, cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(ui_theme::SPACE_2))
                    .when(active_job.as_ref().is_some_and(|j| !j.maintenance), |this| {
                        this.child(
                            settings_command_button(
                                "wiki-cancel-job",
                                khaslana::ui_i18n::text(messages::CANCEL_QUEUE),
                                SettingsButtonTone::Secondary,
                                true,
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.wiki_cancel_active_job();
                                cx.notify();
                            })),
                        )
                    })
                    .when(active_job.is_none() && authorized && stale_count > 0, |this| {
                        let label = khaslana::ui_i18n::format(
                            messages::UPDATE_STALE,
                            &[("count", &stale_count.to_string())],
                        );
                        this.child(
                            settings_command_button(
                                "wiki-update-stale",
                                label,
                                SettingsButtonTone::Primary,
                                can_ai_pages,
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.active_dialog = Some(DialogState::ConfirmWikiBatchGenerate {
                                    count: stale_count,
                                    stale_only: true,
                                });
                                cx.notify();
                            })),
                        )
                    })
                    .when(
                        active_job.is_none() && authorized && stale_count == 0 && pending_count > 0,
                        |this| {
                            let label = khaslana::ui_i18n::format(
                                messages::GENERATE_ALL,
                                &[("count", &pending_count.to_string())],
                            );
                            this.child(
                                settings_command_button(
                                    "wiki-generate-all",
                                    label,
                                    SettingsButtonTone::Primary,
                                    can_ai_pages,
                                    cx,
                                )
                                .h(px(28.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.active_dialog = Some(DialogState::ConfirmWikiBatchGenerate {
                                        count: pending_count,
                                        stale_only: false,
                                    });
                                    cx.notify();
                                })),
                            )
                        },
                    )
                    .when(is_narrow && active_job.is_none() && authorized, |this| {
                        this.child(icon_button(
                            "wiki-replan-outline".into(), ToolbarIcon::Refresh,
                            khaslana::ui_i18n::text(messages::REPLAN_OUTLINE), can_ai_replan,
                        ).on_click(cx.listener(|this, _, _, cx| {
                            this.active_dialog = Some(DialogState::ConfirmWikiReplan);
                            cx.notify();
                        })))
                    })
                    .when(is_narrow && active_job.is_none() && has_exportable_docs, |this| {
                        this.child(icon_button(
                            "wiki-export-md".into(), ToolbarIcon::Download,
                            khaslana::ui_i18n::text(messages::EXPORT_MARKDOWN), true,
                        ).on_click(cx.listener(|this, _, _, cx| {
                            this.wiki_export_markdown();
                            cx.notify();
                        })))
                    })
                    .when(!is_narrow && active_job.is_none() && authorized, |this| {
                        this.child(
                            settings_command_button(
                                "wiki-replan-outline",
                                khaslana::ui_i18n::text(messages::REPLAN_OUTLINE),
                                SettingsButtonTone::Secondary,
                                can_ai_replan,
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_dialog = Some(DialogState::ConfirmWikiReplan);
                                cx.notify();
                            })),
                        )
                    })
                    .when(!is_narrow && active_job.is_none() && has_exportable_docs, |this| {
                        this.child(
                            settings_command_button(
                                "wiki-export-md",
                                khaslana::ui_i18n::text(messages::EXPORT_MARKDOWN),
                                SettingsButtonTone::Secondary,
                                true,
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.wiki_export_markdown();
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        icon_button(
                            "wiki-find-toggle".into(),
                            ToolbarIcon::Search,
                            khaslana::ui_i18n::text(messages::FIND_IN_PAGE_TOOLTIP),
                            true,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_wiki_find(window, cx);
                        })),
                    )
                    .when(is_narrow && can_clear && active_job.is_none(), |this| {
                        this.child(icon_button(
                            "wiki-clear-data".into(), ToolbarIcon::Trash,
                            khaslana::ui_i18n::text(messages::CLEAR_WIKI), !self.wiki.loading,
                        ).on_click(cx.listener(|this, _, _, cx| {
                            this.active_dialog = Some(DialogState::ConfirmWikiClear);
                            cx.notify();
                        })))
                    })
                    .when(!is_narrow && can_clear && active_job.is_none(), |this| {
                        this.child(
                            settings_command_button(
                                "wiki-clear-data",
                                khaslana::ui_i18n::text(messages::CLEAR_WIKI),
                                SettingsButtonTone::Quiet,
                                !self.wiki.loading,
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_dialog = Some(DialogState::ConfirmWikiClear);
                                cx.notify();
                            })),
                        )
                    }),
            )
    }

    fn render_wiki_banners(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let mut items: Vec<gpui::AnyElement> = Vec::new();
        let can_replan = self.ai_settings.is_usable()
            && self.wiki.ready_to_write()
            && self.active_wiki_job().is_none();

        if let Some(err) = &self.wiki.error {
            items.push(inline_error_bubble(khaslana::ui_i18n::resolve(err)).into_any_element());
        }

        if self.wiki.paused_for_git_op {
            items.push(
                wiki_banner(
                    ui_theme::FEEDBACK_WARNING_BG,
                    ui_theme::FEEDBACK_WARNING_BORDER,
                    ui_theme::FEEDBACK_WARNING_TEXT,
                    khaslana::ui_i18n::text(messages::GIT_OP_PAUSED_BANNER).to_string(),
                )
                .into_any_element(),
            );
        }

        if let Some(mismatch) = &self.wiki.branch_mismatch {
            let text = khaslana::ui_i18n::format(
                messages::BRANCH_MISMATCH_BANNER,
                &[
                    ("wiki_branch", &mismatch.wiki_branch),
                    (
                        "wiki_oid",
                        mismatch
                            .wiki_commit_oid
                            .get(..7)
                            .unwrap_or(&mismatch.wiki_commit_oid),
                    ),
                    ("current_branch", &mismatch.current_branch),
                    (
                        "current_oid",
                        mismatch
                            .current_commit_oid
                            .get(..7)
                            .unwrap_or(&mismatch.current_commit_oid),
                    ),
                    ("files", &mismatch.changed_files.to_string()),
                ],
            );
            items.push(
                wiki_banner(
                    ui_theme::FEEDBACK_WARNING_BG,
                    ui_theme::FEEDBACK_WARNING_BORDER,
                    ui_theme::FEEDBACK_WARNING_TEXT,
                    text,
                )
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            settings_command_button(
                                "wiki-sync-branch",
                                khaslana::ui_i18n::text(messages::SYNC_TO_CURRENT_BRANCH),
                                SettingsButtonTone::Secondary,
                                self.active_wiki_job().is_none(),
                                cx,
                            )
                            .h(px(24.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.wiki_sync_to_current_branch();
                                cx.notify();
                            })),
                        )
                        .child(
                            settings_command_button(
                                "wiki-banner-replan",
                                khaslana::ui_i18n::text(messages::REPLAN_OUTLINE),
                                SettingsButtonTone::Secondary,
                                can_replan,
                                cx,
                            )
                            .h(px(24.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.active_dialog = Some(DialogState::ConfirmWikiReplan);
                                cx.notify();
                            })),
                        ),
                )
                .into_any_element(),
            );
        }

        if let Some(drift) = &self.wiki.outline_drift {
            let text = khaslana::ui_i18n::format(
                messages::OUTLINE_DRIFT_BANNER,
                &[
                    ("added", &drift.added_code_files.to_string()),
                    ("removed", &drift.removed_code_files.to_string()),
                ],
            );
            items.push(
                wiki_banner(
                    ui_theme::FEEDBACK_INFO_BG,
                    ui_theme::FEEDBACK_INFO_BORDER,
                    ui_theme::FEEDBACK_INFO_TEXT,
                    text,
                )
                .into_any_element(),
            );
        }

        if let Some(st) = &self.wiki.state
            && !st.language.is_empty()
            && st.language != self.ui_language.kit_locale()
        {
            let text = khaslana::ui_i18n::format(
                messages::LANGUAGE_MISMATCH_BANNER,
                &[("doc_lang", &st.language)],
            );
            items.push(
                wiki_banner(
                    ui_theme::FEEDBACK_INFO_BG,
                    ui_theme::FEEDBACK_INFO_BORDER,
                    ui_theme::FEEDBACK_INFO_TEXT,
                    text,
                )
                .into_any_element(),
            );
        }

        if let Some(job) = self.active_wiki_job() {
            items.push(
                floating_panel()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(ui_theme::TYPE_BODY))
                            .text_color(rgb(ui_theme::PRIMARY))
                            .child(khaslana::ui_i18n::resolve(&job.phase_message)),
                    )
                    .child(linear_progress_bar(job.done.min(job.total.max(1)), job.total.max(1)))
                    .into_any_element(),
            );
        }

        if items.is_empty() {
            None
        } else {
            Some(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(ui_theme::SPACE_1))
                    .children(items),
            )
        }
    }

    /// 左栏：双视角导航（「架构目录」↔「类与方法」），基于 `uniform_list` 虚拟化且完整保留 Kit 按钮键盘语义。
    /// `width` 为 `None` 表示窄窗全宽模式；为 `Some(w)` 表示三栏可拖拽定宽模式。
    fn render_wiki_left_pane(
        &self,
        width: Option<f32>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let stale_count = self.wiki.actionable_stale_count();
        let rows = if self.wiki.left_tab == WikiLeftTab::Symbols {
            Arc::clone(self.wiki.symbol_rows.get_or_init(|| Arc::new(self.build_wiki_left_virtual_rows())))
        } else {
            Arc::new(self.build_wiki_left_virtual_rows())
        };
        let content_present = !rows.is_empty();
        let row_count = rows.len().max(1);
        let is_symbols_tab = self.wiki.left_tab == WikiLeftTab::Symbols;
        let handle = self.uniform_scroll_handle("wiki-left-scroll");
        let list_handle = handle.clone();
        let rows_snapshot = Arc::clone(&rows);

        let virtual_list = div()
            .id("wiki-left-list-container")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .p(px(ui_theme::SPACE_2))
            .child(
                uniform_list(
                    "wiki-left-uniform-list",
                    row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|idx| {
                                if rows_snapshot.is_empty() {
                                    let msg = if is_symbols_tab {
                                        khaslana::ui_i18n::text(messages::SYMBOL_TREE_EMPTY)
                                    } else {
                                        khaslana::ui_i18n::text(messages::OMNI_NO_RESULTS)
                                    };
                                    return div()
                                        .h(px(32.0))
                                        .px(px(8.0))
                                        .flex()
                                        .items_center()
                                        .text_size(px(ui_theme::TYPE_BODY))
                                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                        .child(msg)
                                        .into_any_element();
                                }
                                rows_snapshot
                                    .get(idx)
                                    .cloned()
                                    .map(|row| this.render_wiki_left_virtual_row(row, cx))
                                    .unwrap_or_else(|| div().h(px(30.0)).into_any_element())
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list_handle)
                .with_sizing_behavior(ListSizingBehavior::Auto)
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0)),
            )
            .into_any_element();

        let mut panel = floating_panel()
            .flex()
            .flex_col()
            .min_h(px(0.0))
            .overflow_hidden();
        if let Some(w) = width {
            panel = panel.flex_none().w(px(w)).min_w(px(w));
        } else {
            panel = panel.flex_1().min_w(px(0.0));
        }

        panel
            .child(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(ui_theme::SPACE_2))
                    .p(px(ui_theme::SPACE_2))
                    // 左侧头部作为悬浮面板首行：显式补齐顶部圆角，防止方角底色盖住面板上圆角。
                    .rounded_t(px(ui_theme::RADIUS_PANEL))
                    .bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .border_b_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .child(
                        div()
                            .flex()
                            .gap(px(ui_theme::SPACE_1))
                            .child(
                                segmented_button(
                                    "wiki-left-tab-outline".into(),
                                    self.wiki.left_tab == WikiLeftTab::Outline,
                                    true,
                                )
                                .flex_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.wiki.left_tab = WikiLeftTab::Outline;
                                    cx.notify();
                                }))
                                .child(khaslana::ui_i18n::text(messages::TAB_OUTLINE)),
                            )
                            .child(
                                segmented_button(
                                    "wiki-left-tab-symbols".into(),
                                    self.wiki.left_tab == WikiLeftTab::Symbols,
                                    true,
                                )
                                .flex_1()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.wiki.left_tab = WikiLeftTab::Symbols;
                                    cx.notify();
                                }))
                                .child(khaslana::ui_i18n::text(messages::TAB_SYMBOLS)),
                            ),
                    )
                    .when(
                        self.wiki.left_tab == WikiLeftTab::Outline && !self.wiki.pages.is_empty(),
                        |this| {
                            let stale_label = khaslana::ui_i18n::format(
                                messages::FILTER_STALE,
                                &[("count", &stale_count.to_string())],
                            );
                            this.child(
                                div()
                                    .flex()
                                    .gap(px(ui_theme::SPACE_1))
                                    .child(
                                        segmented_button(
                                            "wiki-filter-all".into(),
                                            !self.wiki.filter_stale_only,
                                            true,
                                        )
                                        .flex_1()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.wiki.filter_stale_only = false;
                                            cx.notify();
                                        }))
                                        .child(khaslana::ui_i18n::text(messages::FILTER_ALL)),
                                    )
                                    .child(
                                        segmented_button(
                                            "wiki-filter-stale".into(),
                                            self.wiki.filter_stale_only,
                                            true,
                                        )
                                        .flex_1()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.wiki.filter_stale_only = true;
                                            cx.notify();
                                        }))
                                        .child(stale_label),
                                    ),
                            )
                        },
                    ),
            )
            // 直接将 scrollable_uniform_frame 作为有界外层 panel 的子元素，不插额外 flex 中间层。
            .child(scrollable_uniform_frame(
                "wiki-left-scroll",
                ScrollbarMode::Vertical,
                virtual_list,
                handle,
                content_present,
                cx,
            ))
    }

    fn build_wiki_left_virtual_rows(&self) -> Vec<WikiLeftVirtualRow> {
        let mut rows = Vec::new();
        match self.wiki.left_tab {
            WikiLeftTab::Outline => {
                if self.wiki.pages.is_empty() {
                    if let Some(graph) = &self.wiki.cluster_graph {
                        for cluster in &graph.clusters {
                            rows.push(WikiLeftVirtualRow::ClusterPreview {
                                id: cluster.id.clone(),
                                name: cluster.suggested_name.clone(),
                                file_count: cluster.file_count,
                                symbol_count: cluster.symbol_count,
                            });
                        }
                    }
                    return rows;
                }
                let active_target = self.active_wiki_job().map(|j| j.current_target.as_str());
                for page in &self.wiki.pages {
                    let stale = self
                        .wiki
                        .staleness
                        .get(&page.slug)
                        .cloned()
                        .unwrap_or(PageStaleness::Fresh);
                    if self.wiki.filter_stale_only && !stale.is_actionable_stale() {
                        continue;
                    }
                    let selected =
                        matches!(&self.wiki.active_view, WikiActiveView::Module(s) if s == &page.slug);
                    let is_running = active_target == Some(page.slug.as_str());
                    let (badge_text, badge_bg, badge_fg) =
                        wiki_page_status_badge(page.status, is_running, &stale);
                    rows.push(WikiLeftVirtualRow::OutlinePage {
                        slug: page.slug.clone(),
                        title: page.title.clone(),
                        indented: page.parent_slug.is_some(),
                        selected,
                        badge_text,
                        badge_bg,
                        badge_fg,
                    });
                }
            }
            WikiLeftTab::Symbols => {
                for group in &self.wiki.symbol_tree {
                    let collapsed = self.wiki.collapsed_symbol_files.contains(&group.file_path);
                    rows.push(WikiLeftVirtualRow::SymbolFileHeader {
                        file_path: group.file_path.clone(),
                        symbol_count: group.symbols.len(),
                        collapsed,
                    });
                    if !collapsed {
                        for leaf in &group.symbols {
                            rows.push(WikiLeftVirtualRow::SymbolLeaf {
                                qualified_name: leaf.qualified_name.clone(),
                                name: leaf.name.clone(),
                                label: leaf.label.clone(),
                                has_ai_note: leaf.has_ai_note,
                            });
                        }
                    }
                }
            }
        }
        rows
    }

    fn render_wiki_left_virtual_row(
        &self,
        row: WikiLeftVirtualRow,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        match row {
            WikiLeftVirtualRow::ClusterPreview {
                id,
                name,
                file_count,
                symbol_count,
            } => {
                let meta = khaslana::ui_i18n::format(
                    messages::CLUSTER_FILE_SYM_SHORT,
                    &[
                        ("files", &file_count.to_string()),
                        ("symbols", &symbol_count.to_string()),
                    ],
                );
                div()
                    .id(gpui::SharedString::from(format!("wiki-cluster-prev-{id}")))
                    .h(px(30.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(ui_theme::TYPE_BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .truncate()
                            .child(name),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family("Consolas")
                            .text_size(px(10.5))
                            .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                            .child(meta),
                    )
                    .into_any_element()
            }
            WikiLeftVirtualRow::OutlinePage {
                slug,
                title,
                indented,
                selected,
                badge_text,
                badge_bg,
                badge_fg,
            } => {
                let tone = if selected {
                    SettingsButtonTone::SelectedTab
                } else {
                    SettingsButtonTone::Quiet
                };
                let indent = if indented { 18.0 } else { 8.0 };
                let target_slug = slug.clone();
                settings_content_button(
                    format!("wiki-page-row-{slug}"),
                    format!("{title} ({badge_text})"),
                    tone,
                    true,
                    cx,
                )
                .w_full()
                .min_w(px(0.0))
                .h(px(30.0))
                .pl(px(indent))
                .pr(px(8.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wiki_open_module_page(target_slug.clone(), true);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w(px(0.0))
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(ui_theme::TYPE_BODY))
                                .font_weight(if selected {
                                    FontWeight::SEMIBOLD
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(rgb(if selected {
                                    ui_theme::CONTENT_PRIMARY
                                } else {
                                    ui_theme::CONTENT_SECONDARY
                                }))
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .flex_none()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded(px(ui_theme::RADIUS_PILL))
                                .bg(rgb(badge_bg))
                                .text_size(px(10.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(badge_fg))
                                .child(badge_text),
                        ),
                )
                .into_any_element()
            }
            WikiLeftVirtualRow::SymbolFileHeader {
                file_path,
                symbol_count,
                collapsed,
            } => {
                let arrow = if collapsed { "▸" } else { "▾" };
                let count_label = khaslana::ui_i18n::format(
                    messages::FILE_SYMBOL_COUNT,
                    &[("count", &symbol_count.to_string())],
                );
                let toggle_path = file_path.clone();
                settings_content_button(
                    format!("wiki-sym-file-{file_path}"),
                    format!("{file_path} ({count_label})"),
                    SettingsButtonTone::Quiet,
                    true,
                    cx,
                )
                .w_full()
                .min_w(px(0.0))
                .h(px(30.0))
                .px(px(6.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wiki.symbol_rows.take();
                    if !this.wiki.collapsed_symbol_files.remove(&toggle_path) {
                        this.wiki.collapsed_symbol_files.insert(toggle_path.clone());
                    }
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w(px(0.0))
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w(px(0.0))
                                .items_center()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.0))
                                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                        .child(arrow),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .font_family("Consolas")
                                        .text_size(px(ui_theme::TYPE_META))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                        .truncate()
                                        .child(file_path),
                                ),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.0))
                                .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                .child(symbol_count.to_string()),
                        ),
                )
                .into_any_element()
            }
            WikiLeftVirtualRow::SymbolLeaf {
                qualified_name,
                name,
                label,
                has_ai_note,
            } => {
                let selected = matches!(&self.wiki.active_view, WikiActiveView::Symbol(qn) if qn == &qualified_name);
                let (tag_bg, tag_fg) = symbol_kind_colors(&label);
                let tone = if selected {
                    SettingsButtonTone::SelectedTab
                } else {
                    SettingsButtonTone::Quiet
                };
                let target_qn = qualified_name.clone();
                settings_content_button(
                    format!("wiki-sym-row-{qualified_name}"),
                    format!("{label} {name}"),
                    tone,
                    true,
                    cx,
                )
                .w_full()
                .min_w(px(0.0))
                .h(px(30.0))
                .pl(px(16.0))
                .pr(px(8.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wiki_open_symbol_lens(target_qn.clone(), true);
                    cx.notify();
                }))
                .child(
                    div()
                        .flex()
                        .w_full()
                        .min_w(px(0.0))
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex_none()
                                .px(px(4.0))
                                .rounded(px(4.0))
                                .bg(rgb(tag_bg))
                                .font_family("Consolas")
                                .text_size(px(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(rgb(tag_fg))
                                .child(short_symbol_label(&label)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .font_family("Consolas")
                                .text_size(px(ui_theme::TYPE_BODY))
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .truncate()
                                .child(name),
                        )
                        .when(has_ai_note, |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .px(px(4.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::PRIMARY))
                                    .child("AI"),
                            )
                        }),
                )
                .into_any_element()
            }
        }
    }

    /// 中间阅读区最大化 / 还原按钮（复用项目 `icon_button` 与 `Fullscreen` / `Restore` 图标）。
    fn wiki_reader_maximize_button(
        &self,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let maximized = self.wiki.reader_maximized;
        let (icon, tip) = if maximized {
            (
                ToolbarIcon::Restore,
                khaslana::ui_i18n::text(messages::READER_RESTORE),
            )
        } else {
            (
                ToolbarIcon::Fullscreen,
                khaslana::ui_i18n::text(messages::READER_MAXIMIZE),
            )
        };
        icon_button(id.into(), icon, tip, true).on_click(cx.listener(|this, _, _, cx| {
            this.wiki.reader_maximized = !this.wiki.reader_maximized;
            cx.notify();
        }))
    }

    /// 聚焦阅读模式顶部常驻条：滚动到长文档底部时依然可一键还原三栏布局。
    fn render_wiki_maximized_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current_title = match &self.wiki.active_view {
            WikiActiveView::Module(slug) => self
                .wiki
                .pages
                .iter()
                .find(|p| &p.slug == slug)
                .map(|p| p.title.clone())
                .unwrap_or_else(|| khaslana::ui_i18n::text(messages::TITLE).to_string()),
            WikiActiveView::Symbol(qn) => self
                .wiki
                .symbol_lens
                .as_ref()
                .map(|l| l.name.clone())
                .unwrap_or_else(|| qn.clone()),
        };
        div()
            .id("wiki-reader-maximized-bar")
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(ui_theme::SPACE_2))
            .px(px(ui_theme::SPACE_3))
            .py(px(6.0))
            .rounded_t(px(ui_theme::RADIUS_PANEL))
            .bg(rgb(ui_theme::WB_SECTION_HEADER))
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .py(px(1.5))
                            .rounded(px(ui_theme::RADIUS_PILL))
                            .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ui_theme::PRIMARY))
                            .child(khaslana::ui_i18n::text(messages::READER_MAXIMIZED_BANNER)),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .text_size(px(ui_theme::TYPE_BODY))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .truncate()
                            .child(current_title),
                    ),
            )
            .child(self.wiki_reader_maximize_button("wiki-reader-restore-top", cx))
    }

    /// 中栏主阅读画布（有界外层 → 可选聚焦条/页内查找条 → `scrollable_frame_when` → 带 `.overflow_y_scroll().track_scroll` 的内容 div）。
    fn render_wiki_center_pane(
        &mut self,
        window: &Window,
        is_narrow: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let maximized_bar = self
            .wiki
            .reader_maximized
            .then(|| self.render_wiki_maximized_bar(cx).into_any_element());
        let find_bar_top_rounded = maximized_bar.is_none();
        let find_bar = self
            .wiki
            .find_open
            .then(|| self.render_wiki_find_bar(window, find_bar_top_rounded, cx).into_any_element());
        let show_maximize_btn = !is_narrow || self.wiki.reader_maximized;
        let body: gpui::AnyElement = match self.wiki.active_view.clone() {
            WikiActiveView::Symbol(qn) => {
                self.render_symbol_lens_body(&qn, show_maximize_btn, cx).into_any_element()
            }
            WikiActiveView::Module(slug) => {
                let authorized = self.wiki.state.as_ref().is_some_and(|s| s.ai_authorized);
                if !authorized || self.wiki.pages.is_empty() {
                    self.render_wiki_onboarding_body(show_maximize_btn, cx).into_any_element()
                } else {
                    self.render_wiki_module_body(&slug, show_maximize_btn, cx).into_any_element()
                }
            }
        };

        let reading_max_w = if self.wiki.reader_maximized { 1120.0 } else { 780.0 };
        let content_handle = self.scroll_handle("wiki-content-scroll");
        let scroll_content = div()
            .id("wiki-content-scroll")
            .flex()
            .flex_col()
            .w_full()
            .overflow_y_scroll()
            .track_scroll(&content_handle)
            .items_center()
            .px(px(20.0))
            .py(px(16.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .max_w(px(reading_max_w))
                    .gap(px(16.0))
                    .child(body),
            )
            .into_any_element();

        floating_panel()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .overflow_hidden()
            .when_some(maximized_bar, |this, bar| this.child(bar))
            .when_some(find_bar, |this, bar| this.child(bar))
            .child(scrollable_frame_when(
                "wiki-content-scroll",
                ScrollbarMode::Vertical,
                scroll_content,
                content_handle,
                true,
                cx,
            ))
    }

    /// 文档阅读区页内查找栏（视觉与交互语义与 `render_browse_code_search_bar` 对齐）。
    fn render_wiki_find_bar(
        &self,
        window: &Window,
        top_rounded: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query_empty = self.wiki_find.value.is_empty();
        let total = self.wiki.find_total;
        let has_matches = total > 0;
        let case_sensitive = self.wiki.find_case_sensitive;
        let counter_text = if query_empty {
            String::new()
        } else if has_matches {
            khaslana::ui_i18n::format(
                messages::FIND_MATCH_COUNTER,
                &[
                    ("current", &(self.wiki.find_current + 1).to_string()),
                    ("total", &total.to_string()),
                ],
            )
        } else {
            khaslana::ui_i18n::text(messages::FIND_NO_MATCHES).to_string()
        };
        let nav_icon_color = if has_matches {
            ui_theme::CONTENT_PRIMARY
        } else {
            ui_theme::CONTENT_TERTIARY
        };

        div()
            .id("wiki-find-bar")
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(ui_theme::SPACE_2))
            .px(px(ui_theme::SPACE_3))
            .py(px(ui_theme::SPACE_2))
            .when(top_rounded, |this| this.rounded_t(px(ui_theme::RADIUS_PANEL)))
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::SURFACE_RAISED))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let control =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                let alt = event.keystroke.modifiers.alt;
                let shift = event.keystroke.modifiers.shift;
                if key == "escape" && !control && !alt {
                    this.close_wiki_find();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if key == "enter"
                    && shift
                    && !control
                    && !alt
                    && !this.kit_field_has_ime_composition(FieldId::WikiFind, window, cx)
                {
                    this.navigate_wiki_find(false);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if key == "f3" && !control && !alt {
                    this.navigate_wiki_find(!shift);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.0))
                    .max_w(px(340.0))
                    .child(self.input(FieldId::WikiFind, true, window, cx)),
            )
            .when(!counter_text.is_empty(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .min_w(px(48.0))
                        .text_size(px(ui_theme::TYPE_META))
                        .font_family("Consolas")
                        .text_color(rgb(if has_matches {
                            ui_theme::CONTENT_SECONDARY
                        } else {
                            ui_theme::DESTRUCTIVE
                        }))
                        .child(counter_text),
                )
            })
            .child(
                div()
                    .id("wiki-find-case")
                    .flex_none()
                    .h(px(26.0))
                    .px(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui_theme::RADIUS_XS))
                    .border_1()
                    .border_color(rgb(if case_sensitive {
                        ui_theme::PRIMARY
                    } else {
                        ui_theme::BORDER_MUTED
                    }))
                    .bg(rgb(if case_sensitive {
                        ui_theme::PRIMARY_SUBTLE
                    } else {
                        ui_theme::SURFACE_BASE
                    }))
                    .text_size(px(ui_theme::TYPE_META))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if case_sensitive {
                        ui_theme::PRIMARY
                    } else {
                        ui_theme::CONTENT_SECONDARY
                    }))
                    .cursor_pointer()
                    .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                    .tooltip(|_window, cx| {
                        tooltip_text(khaslana::ui_i18n::text(messages::FIND_CASE_SENSITIVE), cx)
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_wiki_find_case();
                        cx.notify();
                    }))
                    .child("Aa"),
            )
            .child(
                div()
                    .id("wiki-find-prev")
                    .flex_none()
                    .size(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui_theme::RADIUS_XS))
                    .when(has_matches, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                    })
                    .tooltip(|_window, cx| {
                        tooltip_text(khaslana::ui_i18n::text(messages::FIND_PREV_MATCH), cx)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if has_matches {
                            this.navigate_wiki_find(false);
                            cx.notify();
                        }
                    }))
                    .child(toolbar_icon_with_size(
                        ToolbarIcon::ArrowUp,
                        nav_icon_color,
                        14.0,
                        16.0,
                    )),
            )
            .child(
                div()
                    .id("wiki-find-next")
                    .flex_none()
                    .size(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui_theme::RADIUS_XS))
                    .when(has_matches, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                    })
                    .tooltip(|_window, cx| {
                        tooltip_text(khaslana::ui_i18n::text(messages::FIND_NEXT_MATCH), cx)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if has_matches {
                            this.navigate_wiki_find(true);
                            cx.notify();
                        }
                    }))
                    .child(toolbar_icon_rotated(
                        ToolbarIcon::ArrowUp,
                        nav_icon_color,
                        180.0,
                    )),
            )
            .child(
                icon_button(
                    "wiki-find-close".into(),
                    ToolbarIcon::Close,
                    khaslana::ui_i18n::text(messages::FIND_CLOSE),
                    true,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.close_wiki_find();
                    cx.notify();
                })),
            )
    }

    /// 首次进入：0 Token 本地聚类模块骨架 + 一次性外发轻确认卡。
    fn render_wiki_onboarding_body(
        &self,
        show_maximize_btn: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let graph = self.wiki.cluster_graph.as_ref();
        let clusters_n = graph.map_or(0, |g| g.clusters.len());
        let files_n = graph.map_or(0, |g| g.total_files);
        let syms_n = graph.map_or(0, |g| g.total_symbols);
        let ai_ready = self.ai_settings.is_usable();
        let has_job = self.active_wiki_job().is_some();

        let title = khaslana::ui_i18n::format(
            messages::ONBOARDING_TITLE,
            &[
                ("clusters", &clusters_n.to_string()),
                ("files", &files_n.to_string()),
                ("symbols", &syms_n.to_string()),
            ],
        );

        let mut root = div().flex().flex_col().gap(px(16.0));
        root = root.child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .p(px(16.0))
                .rounded(px(ui_theme::RADIUS_PANEL))
                .border_1()
                .border_color(rgb(ui_theme::PRIMARY))
                .bg(rgb(ui_theme::WB_SECTION_HEADER))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .px(px(8.0))
                                .py(px(2.0))
                                .rounded(px(ui_theme::RADIUS_PILL))
                                .bg(rgb(ui_theme::COLOR_SUCCESS))
                                .text_size(px(ui_theme::TYPE_META))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(ui_theme::COLOR_SUCCESS_FOREGROUND))
                                .child(khaslana::ui_i18n::text(messages::ONBOARDING_BADGE)),
                        )
                        .when(show_maximize_btn, |this| {
                            this.child(self.wiki_reader_maximize_button(
                                "wiki-reader-maximize-onboarding",
                                cx,
                            ))
                        }),
                )
                .child(
                    div()
                        .text_size(px(ui_theme::TYPE_PAGE_TITLE))
                        .font_weight(FontWeight::BOLD)
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(21.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(if ai_ready && (self.wiki.has_symbol_notes || self.wiki.state.as_ref().is_some_and(|s| s.ai_authorized)) {
                            khaslana::ui_i18n::text(messages::ONBOARDING_WITH_NOTES)
                        } else if ai_ready {
                            khaslana::ui_i18n::text(messages::ONBOARDING_DESC)
                        } else {
                            khaslana::ui_i18n::text(messages::AI_NOT_CONFIGURED_HINT)
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(if ai_ready {
                            settings_command_button(
                                "wiki-authorize-start",
                                khaslana::ui_i18n::text(messages::ONBOARDING_CTA),
                                SettingsButtonTone::Primary,
                                !has_job && self.wiki.ready_to_write(),
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.wiki_start_outline_and_overview();
                                cx.notify();
                            }))
                            .into_any_element()
                        } else {
                            settings_command_button(
                                "wiki-open-ai-settings",
                                khaslana::ui_i18n::text(messages::OPEN_AI_SETTINGS),
                                SettingsButtonTone::Primary,
                                true,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.open_settings_center();
                                this.select_settings_category(SettingsCategory::Ai);
                                cx.notify();
                            }))
                            .into_any_element()
                        }),
                ),
        );

        if let Some(graph) = graph {
            let mut grid = div().flex().flex_col().gap(px(10.0));
            for cluster in &graph.clusters {
                grid = grid.child(render_cluster_skeleton_card(cluster, cx));
            }
            root = root.child(grid);
        }
        root
    }

    /// 模块/总览文档舒适阅读视图。
    fn render_wiki_module_body(
        &mut self,
        slug: &str,
        show_maximize_btn: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let Some(page) = self
            .wiki
            .pages
            .iter()
            .find(|p| p.slug == slug)
            .cloned()
            .or_else(|| self.wiki.pages.first().cloned())
        else {
            return div();
        };

        let stale = self
            .wiki
            .staleness
            .get(&page.slug)
            .cloned()
            .unwrap_or(PageStaleness::Fresh);
        let is_base_lost = matches!(stale, PageStaleness::BaseUnavailable { .. });
        let is_running = self
            .active_wiki_job()
            .is_some_and(|j| j.current_target == page.slug);
        let streaming_preview = self
            .active_wiki_job()
            .filter(|j| j.current_target == page.slug && !j.streaming_preview.is_empty())
            .map(|j| j.streaming_preview.clone());
        let can_ai = self.ai_settings.is_usable()
            && self.wiki.ready_to_write()
            && self.wiki.branch_mismatch.is_none()
            && self.active_wiki_job().is_none();

        let kind_label = match page.kind {
            WikiPageKind::Overview => khaslana::ui_i18n::text(messages::KIND_OVERVIEW),
            WikiPageKind::Module => khaslana::ui_i18n::text(messages::KIND_MODULE),
        };
        let short_commit = page
            .base_commit_oid
            .get(..7)
            .unwrap_or(&page.base_commit_oid)
            .to_string();

        // Hero 速览带 + 操作按钮。
        let slug_inc = page.slug.clone();
        let slug_full = page.slug.clone();
        let md_for_copy = page.markdown.clone();
        let mut hero = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(px(ui_theme::RADIUS_PANEL))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_SECTION_HEADER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .px(px(8.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::PRIMARY))
                                    .child(kind_label),
                            )
                            .when(!short_commit.is_empty(), |this| {
                                this.child(
                                    div()
                                        .font_family("Consolas")
                                        .text_size(px(ui_theme::TYPE_META))
                                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                        .child(format!("@ {short_commit}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .when(
                                matches!(
                                    page.status,
                                    WikiPageStatus::Pending | WikiPageStatus::Failed
                                ) || (page.status == WikiPageStatus::Generating && !is_running),
                                |this| {
                                    let btn_label = if page.status == WikiPageStatus::Failed {
                                        khaslana::ui_i18n::text(messages::RETRY_PAGE)
                                    } else {
                                        khaslana::ui_i18n::text(messages::GENERATE_PAGE)
                                    };
                                    let s = slug_full.clone();
                                    this.child(
                                        settings_command_button(
                                            "wiki-page-gen",
                                            btn_label,
                                            SettingsButtonTone::Primary,
                                            can_ai,
                                            cx,
                                        )
                                        .h(px(28.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.wiki_start_single_page(s.clone(), false);
                                            cx.notify();
                                        })),
                                    )
                                },
                            )
                            .when(
                                page.status == WikiPageStatus::Ready
                                    && matches!(
                                        stale,
                                        PageStaleness::Direct { .. }
                                            | PageStaleness::Indirect { .. }
                                    ),
                                |this| {
                                    let s = slug_inc.clone();
                                    this.child(
                                        settings_command_button(
                                            "wiki-page-inc-update",
                                            khaslana::ui_i18n::text(messages::INCREMENTAL_UPDATE),
                                            SettingsButtonTone::Primary,
                                            can_ai,
                                            cx,
                                        )
                                        .h(px(28.0))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.wiki_start_single_page(s.clone(), true);
                                            cx.notify();
                                        })),
                                    )
                                },
                            )
                            .when(page.status == WikiPageStatus::Ready, |this| {
                                let s = slug_full.clone();
                                let copy_text = md_for_copy.clone();
                                this.child(
                                    settings_command_button(
                                        "wiki-page-copy",
                                        khaslana::ui_i18n::text(messages::COPY_MARKDOWN),
                                        SettingsButtonTone::Secondary,
                                        !copy_text.is_empty(),
                                        cx,
                                    )
                                    .h(px(28.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                            copy_text.clone(),
                                        ));
                                        this.status = khaslana::ui_i18n::encode(
                                            messages::COPIED_MARKDOWN,
                                            &[],
                                        );
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    settings_command_button(
                                        "wiki-page-rewrite",
                                        khaslana::ui_i18n::text(messages::FULL_REWRITE),
                                        if is_base_lost {
                                            SettingsButtonTone::Primary
                                        } else {
                                            SettingsButtonTone::Secondary
                                        },
                                        can_ai,
                                        cx,
                                    )
                                    .h(px(28.0))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.wiki_start_single_page(s.clone(), false);
                                        cx.notify();
                                    })),
                                )
                            })
                            .when(show_maximize_btn, |this| {
                                this.child(self.wiki_reader_maximize_button(
                                    "wiki-reader-maximize-module",
                                    cx,
                                ))
                            }),
                    ),
            )
            .child(
                div()
                    .text_size(px(19.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(page.title.clone()),
            )
            .when(!page.summary.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(21.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(page.summary.clone()),
                )
            });

        // 工作区未提交改动命中本页依赖文件时的弱提示。
        let worktree_dirty = self.snapshot.as_ref().is_some_and(|snap| {
            snap.changes.iter().any(|c| {
                let p = c.path.replace('\\', "/");
                page.owned_files.iter().any(|f| f == &p)
            })
        });
        if worktree_dirty {
            hero = hero.child(
                div()
                    .text_size(px(ui_theme::TYPE_META))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(khaslana::ui_i18n::text(messages::WORKTREE_DIRTY_NOTE)),
            );
        }

        let mut root = div().flex().flex_col().gap(px(14.0)).child(hero);

        // 过期或错误详情条。
        match &stale {
            PageStaleness::Direct { files } => {
                root = root.child(wiki_banner(
                    ui_theme::FEEDBACK_WARNING_BG,
                    ui_theme::FEEDBACK_WARNING_BORDER,
                    ui_theme::FEEDBACK_WARNING_TEXT,
                    khaslana::ui_i18n::format(
                        messages::STALE_DIRECT_DETAIL,
                        &[("files", &files.join(", "))],
                    ),
                ));
            }
            PageStaleness::Indirect { symbols } => {
                root = root.child(wiki_banner(
                    ui_theme::FEEDBACK_WARNING_BG,
                    ui_theme::FEEDBACK_WARNING_BORDER,
                    ui_theme::FEEDBACK_WARNING_TEXT,
                    khaslana::ui_i18n::format(
                        messages::STALE_INDIRECT_DETAIL,
                        &[("symbols", &symbols.join(", "))],
                    ),
                ));
            }
            PageStaleness::BaseUnavailable { commit_oid } => {
                root = root.child(wiki_banner(
                    ui_theme::FEEDBACK_ERROR_BG,
                    ui_theme::FEEDBACK_ERROR_BORDER,
                    ui_theme::FEEDBACK_ERROR_TEXT,
                    khaslana::ui_i18n::format(
                        messages::STALE_BASE_LOST_DETAIL,
                        &[("commit", commit_oid.get(..7).unwrap_or(commit_oid))],
                    ),
                ));
            }
            PageStaleness::Touched { .. } | PageStaleness::Fresh => {}
        }

        if !page.error_message.is_empty() {
            root = root.child(inline_error_bubble(khaslana::ui_i18n::resolve(
                &page.error_message,
            )));
        }

        // 模块上下游依赖区（图谱驱动，替代 Mermaid）。
        if let Some(deps_card) = self.render_module_deps_card(&page, cx) {
            root = root.child(deps_card);
        }

        // 正文区：重生成期间保留旧正文可读；无旧正文且流式预览中时禁用链接点击。
        if is_running {
            root = root.child(wiki_banner(
                ui_theme::PRIMARY_SUBTLE,
                ui_theme::PRIMARY,
                ui_theme::PRIMARY,
                khaslana::ui_i18n::text(messages::STREAMING_PREVIEW_NOTE).to_string(),
            ));
        }

        if !page.markdown.trim().is_empty() {
            let blocks = self.wiki.cached_blocks(&page.slug, &page.markdown);
            let link_handler: Option<MdLinkHandler> = (!is_running && !is_base_lost).then(|| {
                let entity = cx.entity().downgrade();
                Arc::new(move |uri: &str, _window: &mut Window, app: &mut gpui::App| {
                    let uri = uri.to_string();
                    let _ = entity.update(app, |this, cx| {
                        this.wiki_handle_uri(&uri);
                        cx.notify();
                    });
                }) as MdLinkHandler
            });
            let heading_map = Arc::clone(&self.wiki.heading_screen_y);
            let tracker: MdHeadingBoundsTracker = Arc::new(move |block_idx, bounds| {
                if let Ok(mut guard) = heading_map.lock() {
                    guard.insert(block_idx, f32::from(bounds.origin.y));
                }
            });
            let copy_handler = self.wiki_code_copy_handler(cx);
            let search_highlight = self.wiki_markdown_search_highlight();
            root = root.child(render_markdown_blocks_ex(
                &format!("wiki-md-{}", page.slug),
                &blocks,
                link_handler,
                Some(copy_handler),
                Some(tracker),
                search_highlight,
                true,
            ));
        } else if let Some(preview) = streaming_preview {
            let preview_blocks = parse_markdown_blocks(&preview);
            root = root.child(render_markdown_blocks(
                &format!("wiki-stream-{}", page.slug),
                &preview_blocks,
                None,
                true,
            ));
        } else {
            // Pending 页展示本地聚类骨架，零等待可读。
            root = root.child(self.render_pending_page_skeleton(&page, cx));
        }

        // 页尾「源码证据（Verified Sources）」：标准 Kit Button，承担键盘等价路径。
        if !page.verified_citations.is_empty() {
            let mut sources_list = div().flex().flex_col().gap(px(6.0));
            for (idx, cite) in page.verified_citations.iter().enumerate() {
                let uri = cite.uri.clone();
                let loc = match (cite.start_line, cite.end_line) {
                    (Some(s), Some(e)) if e > s => format!("{}:L{s}-L{e}", cite.file_path),
                    (Some(s), _) => format!("{}:L{s}", cite.file_path),
                    _ => cite.file_path.clone(),
                };
                sources_list = sources_list.child(
                    settings_content_button(
                        format!("wiki-source-btn-{idx}"),
                        format!("{} ({loc})", cite.label),
                        SettingsButtonTone::Secondary,
                        !is_base_lost,
                        cx,
                    )
                    .w_full()
                    .h_auto()
                    .py(px(6.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_handle_uri(&uri);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(ui_theme::TYPE_BODY))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(ui_theme::PRIMARY))
                                            .truncate()
                                            .child(cite.label.clone()),
                                    )
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(px(ui_theme::TYPE_META))
                                            .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                            .truncate()
                                            .child(loc),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(ui_theme::TYPE_META))
                                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                    .child(khaslana::ui_i18n::text(messages::OPEN_SOURCE_BTN)),
                            ),
                    ),
                );
            }

            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .pt(px(12.0))
                    .border_t_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .child(
                        div()
                            .text_size(px(ui_theme::TYPE_META))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(khaslana::ui_i18n::text(messages::VERIFIED_SOURCES_TITLE)),
                    )
                    .child(sources_list),
            );
        }

        root
    }

    /// 0 Token 类/方法聚焦视图（Symbol Wiki Lens）渲染。
    fn render_symbol_lens_body(
        &mut self,
        _qn: &str,
        show_maximize_btn: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if self.wiki.symbol_lens_loading {
            return div()
                .py(px(24.0))
                .child(wiki_inline_loading_card(
                    khaslana::ui_i18n::text(messages::LOADING_SYMBOL_LENS),
                    None,
                ));
        }
        let Some(lens) = self.wiki.symbol_lens.clone() else {
            return div().child(empty_state(
                khaslana::ui_i18n::text(messages::TITLE),
                khaslana::ui_i18n::text(messages::SYMBOL_TREE_EMPTY),
            ));
        };

        let can_ai = self.ai_settings.is_usable()
            && self.wiki.ready_to_write()
            && self.wiki.branch_mismatch.is_none()
            && self.active_wiki_job().is_none();
        let has_ready_note = lens
            .ai_note
            .as_ref()
            .is_some_and(|n| n.status == WikiPageStatus::Ready && !n.markdown.trim().is_empty());
        let (tag_bg, tag_fg) = symbol_kind_colors(&lens.label);

        let jump_commit = lens.commit_oid.clone();
        let jump_file = lens.file_path.clone();
        let jump_lines = (lens.start_line > 0).then(|| {
            (lens.start_line as usize)..=(lens.end_line.max(lens.start_line) as usize)
        });
        let open_src_label = khaslana::ui_i18n::format(
            messages::SYMBOL_OPEN_SOURCE,
            &[("line", &lens.start_line.max(1).to_string())],
        );
        let lens_for_ai = lens.clone();

        // 顶部面包屑 + 操作条。
        let top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .min_w(px(0.0))
                    .when(!self.wiki.nav_history.is_empty(), |this| {
                        this.child(
                            settings_command_button(
                                "wiki-sym-back",
                                khaslana::ui_i18n::text(messages::SYMBOL_NAV_BACK),
                                SettingsButtonTone::Quiet,
                                true,
                                cx,
                            )
                            .h(px(26.0))
                            .min_w(px(0.0))
                            .px(px(8.0))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.wiki_navigate_back();
                                cx.notify();
                            })),
                        )
                    })
                    .when_some(lens.module_slug.clone(), |this, mod_slug| {
                        let title = lens
                            .module_title
                            .clone()
                            .unwrap_or_else(|| mod_slug.clone());
                        this.child(
                            settings_command_button(
                                "wiki-sym-crumb-mod",
                                title,
                                SettingsButtonTone::Quiet,
                                true,
                                cx,
                            )
                            .h(px(26.0))
                            .min_w(px(0.0))
                            .px(px(8.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.wiki_open_module_page(mod_slug.clone(), true);
                                cx.notify();
                            })),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        settings_command_button(
                            "wiki-sym-open-source",
                            open_src_label,
                            SettingsButtonTone::Secondary,
                            !jump_commit.is_empty(),
                            cx,
                        )
                        .h(px(28.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_browse_from_wiki(
                                jump_commit.clone(),
                                jump_file.clone(),
                                jump_lines.clone(),
                            );
                            cx.notify();
                        })),
                    )
                    .child(
                        settings_command_button(
                            "wiki-sym-ai-dive",
                            if has_ready_note {
                                khaslana::ui_i18n::text(messages::SYMBOL_AI_REFRESH)
                            } else {
                                khaslana::ui_i18n::text(messages::SYMBOL_AI_DEEP_DIVE)
                            },
                            SettingsButtonTone::Primary,
                            can_ai,
                            cx,
                        )
                        .h(px(28.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.wiki_request_symbol_ai_dive(lens_for_ai.clone());
                            cx.notify();
                        })),
                    )
                    .when(show_maximize_btn, |this| {
                        this.child(self.wiki_reader_maximize_button(
                            "wiki-reader-maximize-symbol",
                            cx,
                        ))
                    }),
            );

        // Hero 身份与签名卡。
        let hero = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(16.0))
            .rounded(px(ui_theme::RADIUS_PANEL))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_SECTION_HEADER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(tag_bg))
                            .font_family("Consolas")
                            .text_size(px(11.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(tag_fg))
                            .child(lens.label.clone()),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(px(ui_theme::TYPE_META))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(format!(
                                "{}:L{}-L{}",
                                lens.file_path, lens.start_line, lens.end_line
                            )),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(ui_theme::RADIUS_PILL))
                            .bg(rgb(ui_theme::COLOR_SUCCESS))
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(ui_theme::COLOR_SUCCESS_FOREGROUND))
                            .child(khaslana::ui_i18n::text(messages::SYMBOL_ZERO_TOKEN_BADGE)),
                    ),
            )
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(px(18.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(lens.name.clone()),
            )
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(px(ui_theme::TYPE_META))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(lens.qualified_name.clone()),
            )
            .when(!lens.docstring.trim().is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(13.0))
                        .line_height(px(21.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(lens.docstring.clone()),
                )
            })
            .when(!lens.signature.trim().is_empty(), |this| {
                this.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(ui_theme::RADIUS_SM))
                        .border_1()
                        .border_color(rgb(ui_theme::BORDER_MUTED))
                        .bg(rgb(ui_theme::SURFACE_SUNKEN))
                        .font_family("Consolas")
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .child(lens.signature.clone()),
                )
            });

        let mut root = div().flex().flex_col().gap(px(14.0)).child(top_row).child(hero);

        // AI 深度解读区（已缓存展示正文 + 懒标脏提示；未生成展示轻量引导条）。
        if let Some(note) = &lens.ai_note
            && !note.markdown.trim().is_empty()
        {
            let blocks = self
                .wiki
                .cached_blocks(&format!("sym:{}", note.qualified_name), &note.markdown);
            let entity = cx.entity().downgrade();
            let handler: MdLinkHandler = Arc::new(move |uri: &str, _w, app| {
                let uri = uri.to_string();
                let _ = entity.update(app, |this, cx| {
                    this.wiki_handle_uri(&uri);
                    cx.notify();
                });
            });
            let copy_handler = self.wiki_code_copy_handler(cx);
            let search_highlight = self.wiki_markdown_search_highlight();
            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(14.0))
                    .rounded(px(ui_theme::RADIUS_PANEL))
                    .border_1()
                    .border_l(px(3.0))
                    .border_color(rgb(ui_theme::PRIMARY))
                    .bg(rgb(ui_theme::WB_PANEL))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgb(ui_theme::PRIMARY))
                                    .child(khaslana::ui_i18n::text(messages::SYMBOL_AI_CARD_TITLE)),
                            )
                            .when(lens.ai_note_staleness.is_actionable_stale(), |this| {
                                this.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.0))
                                        .rounded(px(ui_theme::RADIUS_PILL))
                                        .bg(rgb(ui_theme::FEEDBACK_WARNING_BG))
                                        .text_size(px(10.0))
                                        .text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))
                                        .child(khaslana::ui_i18n::text(if matches!(lens.ai_note_staleness, PageStaleness::BaseUnavailable { .. }) {
                                            messages::STALE_BASE_UNAVAILABLE
                                        } else { messages::STALE_DIRECT })),
                                )
                            }),
                    )
                    .child(render_markdown_blocks_ex(
                        &format!("wiki-sym-md-{}", note.symbol_name),
                        &blocks,
                        (!matches!(lens.ai_note_staleness, PageStaleness::BaseUnavailable { .. })).then_some(handler),
                        Some(copy_handler),
                        None,
                        search_highlight,
                        true,
                    )),
            );
        } else {
            root = root.child(
                div()
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::SYMBOL_AI_PROMPT_HINT)),
            );
        }

        // 交互式 1 跳调用拓扑泳道（Callers → Current → Callees，点击任意节点连续下钻）。
        root = root.child(self.render_symbol_call_swimlane(&lens, cx));

        // 成员方法列表。
        if !lens.members.is_empty() {
            let mut mlist = div()
                .flex()
                .flex_col()
                .rounded(px(ui_theme::RADIUS_MD))
                .border_1()
                .border_color(rgb(ui_theme::BORDER_MUTED))
                .overflow_hidden();
            for (idx, member) in lens.members.iter().enumerate() {
                let mqn = member.qualified_name.clone();
                mlist = mlist.child(
                    settings_content_button(
                        format!("wiki-member-{idx}"),
                        member.name.clone(),
                        SettingsButtonTone::Quiet,
                        true,
                        cx,
                    )
                    .w_full()
                    .h_auto()
                    .px(px(10.0))
                    .py(px(6.0))
                    .when(idx > 0, |this| {
                        this.border_t_1().border_color(rgb(ui_theme::BORDER_MUTED))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_symbol_lens(mqn.clone(), true);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui_theme::PRIMARY))
                                    .truncate()
                                    .child(if member.signature.is_empty() {
                                        member.name.clone()
                                    } else {
                                        member.signature.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_META))
                                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                    .child(format!("L{}", member.start_line)),
                            ),
                    ),
                );
            }
            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(ui_theme::TYPE_TITLE))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(khaslana::ui_i18n::text(messages::SYMBOL_MEMBERS_TITLE)),
                    )
                    .child(mlist),
            );
        }

        // 定义处源码片段预览（0 Token 本地快照读取，支持文本选择复制）。
        if !lens.source_lines.is_empty() {
            let mut snippet = String::new();
            for (idx, line) in lens.source_lines.iter().take(60).enumerate() {
                snippet.push_str(&format!("{:>4} | {}\n", lens.start_line as usize + idx, line));
            }
            if lens.source_truncated || lens.source_lines.len() > 60 {
                snippet.push_str("   …\n");
            }
            root = root.child(
                div()
                    .p(px(12.0))
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::SURFACE_SUNKEN))
                    .font_family("Consolas")
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .cursor_text()
                    .child(gpui_kit::base::SelectableText::new(
                        format!("wiki-sym-src-{}", lens.qualified_name),
                        snippet.trim_end().to_string(),
                    )),
            );
        }

        // 所属模块文档摘录卡。
        if let Some(mod_slug) = lens.module_slug.clone() {
            let mod_title = lens
                .module_title
                .clone()
                .unwrap_or_else(|| mod_slug.clone());
            let heading = khaslana::ui_i18n::format(
                messages::SYMBOL_MODULE_EXCERPT,
                &[("title", &mod_title)],
            );
            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(14.0))
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .child(heading),
                            )
                            .child(
                                settings_command_button(
                                    "wiki-sym-read-mod",
                                    khaslana::ui_i18n::text(messages::SYMBOL_READ_FULL_MODULE),
                                    SettingsButtonTone::Quiet,
                                    true,
                                    cx,
                                )
                                .h(px(24.0))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.wiki_open_module_page(mod_slug.clone(), true);
                                    cx.notify();
                                })),
                            ),
                    )
                    .when_some(lens.module_excerpt.clone(), |this, excerpt| {
                        this.child(
                            div()
                                .text_size(px(12.5))
                                .line_height(px(20.0))
                                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                .child(excerpt),
                        )
                    }),
            );
        }

        root
    }

    fn render_symbol_call_swimlane(
        &self,
        lens: &SymbolLensModel,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let callers_title = khaslana::ui_i18n::format(
            messages::SYMBOL_CALLERS,
            &[("count", &lens.callers.len().to_string())],
        );
        let callees_title = khaslana::ui_i18n::format(
            messages::SYMBOL_CALLEES,
            &[("count", &lens.callees.len().to_string())],
        );

        let mut callers_col = div().flex().flex_1().min_w(px(0.0)).flex_col().gap(px(6.0)).child(
            div()
                .text_size(px(ui_theme::TYPE_META))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                .child(callers_title),
        );
        if lens.callers.is_empty() {
            callers_col = callers_col.child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(khaslana::ui_i18n::text(messages::SYMBOL_NO_CALLERS)),
            );
        } else {
            for (idx, item) in lens.callers.iter().enumerate() {
                let qn = item.qualified_name.clone();
                callers_col = callers_col.child(
                    settings_content_button(
                        format!("wiki-caller-{idx}"),
                        item.name.clone(),
                        SettingsButtonTone::Secondary,
                        true,
                        cx,
                    )
                    .w_full()
                    .h_auto()
                    .py(px(6.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_symbol_lens(qn.clone(), true);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .truncate()
                                    .child(item.name.clone()),
                            )
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(10.5))
                                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                    .truncate()
                                    .child(item.file_path.clone()),
                            ),
                    ),
                );
            }
        }

        let center_col = div()
            .flex()
            .flex_none()
            .w(px(176.0))
            .flex_col()
            .items_center()
            .justify_center()
            .p(px(12.0))
            .rounded(px(ui_theme::RADIUS_MD))
            .border_2()
            .border_color(rgb(ui_theme::PRIMARY))
            .bg(rgb(ui_theme::PRIMARY_SUBTLE))
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(px(13.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ui_theme::PRIMARY))
                    .truncate()
                    .child(lens.name.clone()),
            )
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(px(10.5))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .truncate()
                    .child(lens.file_path.clone()),
            );

        let mut callees_col = div().flex().flex_1().min_w(px(0.0)).flex_col().gap(px(6.0)).child(
            div()
                .text_size(px(ui_theme::TYPE_META))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                .child(callees_title),
        );
        if lens.callees.is_empty() {
            callees_col = callees_col.child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(khaslana::ui_i18n::text(messages::SYMBOL_NO_CALLEES)),
            );
        } else {
            for (idx, item) in lens.callees.iter().enumerate() {
                let qn = item.qualified_name.clone();
                callees_col = callees_col.child(
                    settings_content_button(
                        format!("wiki-callee-{idx}"),
                        item.name.clone(),
                        SettingsButtonTone::Secondary,
                        true,
                        cx,
                    )
                    .w_full()
                    .h_auto()
                    .py(px(6.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_symbol_lens(qn.clone(), true);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w_full()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .truncate()
                                    .child(item.name.clone()),
                            )
                            .child(
                                div()
                                    .font_family("Consolas")
                                    .text_size(px(10.5))
                                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                    .truncate()
                                    .child(item.file_path.clone()),
                            ),
                    ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(ui_theme::TYPE_TITLE))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(khaslana::ui_i18n::text(messages::SYMBOL_CALL_GRAPH_TITLE)),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(10.0))
                    .p(px(12.0))
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .child(callers_col)
                    .child(center_col)
                    .child(callees_col),
            )
    }

    /// 右栏轻锚点面板（宽窗模块文档专属：页内目录 TOC + 本页核心类/方法速查）。
    /// 无 TOC 且无核心符号时返回 `None`，避免渲染空栏与多余的拖拽分割线。
    fn render_wiki_right_toc_pane(
        &mut self,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let page = match &self.wiki.active_view {
            WikiActiveView::Module(slug) => self
                .wiki
                .pages
                .iter()
                .find(|p| &p.slug == slug)
                .cloned(),
            WikiActiveView::Symbol(_) => None,
        }?;

        let toc = if !page.markdown.trim().is_empty() {
            let blocks = self.wiki.cached_blocks(&page.slug, &page.markdown);
            extract_markdown_toc(&blocks)
        } else {
            Vec::new()
        };

        // 本页核心符号：优先 focus_symbols，辅以 verified_citations 中的 Symbol 引文。
        let mut key_syms: Vec<(String, String)> = Vec::new();
        let mut seen = HashSet::new();
        for qn in &page.focus_symbols {
            if seen.insert(qn.clone()) {
                let short = qn.rsplit([':', '.']).next().unwrap_or(qn).to_string();
                key_syms.push((qn.clone(), short));
            }
        }
        for c in &page.verified_citations {
            if let Some(qn) = &c.qualified_name
                && seen.insert(qn.clone())
            {
                key_syms.push((qn.clone(), c.label.clone()));
            }
        }
        if toc.is_empty() && key_syms.is_empty() {
            return None;
        }

        let mut rail = div()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(width))
            .min_w(px(width))
            .min_h(px(0.0))
            .gap(px(ui_theme::SPACE_2));

        if !toc.is_empty() {
            let mut toc_box = floating_panel()
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(3.0))
                .p(px(12.0))
                .child(
                    div()
                        .text_size(px(ui_theme::TYPE_META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(khaslana::ui_i18n::text(messages::TOC_TITLE)),
                );
            for (idx, item) in toc.iter().take(12).enumerate() {
                let indent = f32::from(item.level.saturating_sub(1)) * 8.0;
                let block_index = item.block_index;
                toc_box = toc_box.child(
                    settings_command_button(
                        format!("wiki-toc-btn-{idx}"),
                        item.text.clone(),
                        SettingsButtonTone::Quiet,
                        true,
                        cx,
                    )
                    .w_full()
                    .min_w(px(0.0))
                    .h(px(26.0))
                    .pl(px(6.0 + indent))
                    .pr(px(6.0))
                    .justify_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_scroll_to_heading_block(block_index);
                        cx.notify();
                    })),
                );
            }
            rail = rail.child(toc_box);
        }

        if !key_syms.is_empty() {
            let mut sym_box = floating_panel()
                .flex()
                .flex_1()
                .min_h(px(0.0))
                .flex_col()
                .gap(px(6.0))
                .p(px(12.0))
                .child(
                    div()
                        .text_size(px(ui_theme::TYPE_META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(khaslana::ui_i18n::text(messages::KEY_SYMBOLS_TITLE)),
                );
            for (idx, (qn, short)) in key_syms.into_iter().take(12).enumerate() {
                sym_box = sym_box.child(
                    settings_command_button(
                        format!("wiki-right-sym-{idx}"),
                        short,
                        SettingsButtonTone::Secondary,
                        self.wiki.snapshot.is_some(),
                        cx,
                    )
                    .w_full()
                    .h(px(28.0))
                    .justify_start()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_symbol_lens(qn.clone(), true);
                        cx.notify();
                    })),
                );
            }
            rail = rail.child(sym_box);
        }

        Some(rail)
    }

    /// 点击右侧页内目录 TOC 时，按标题块最近一帧记录的布局坐标精准滚动主阅读画布。
    fn wiki_scroll_to_heading_block(&self, block_index: usize) {
        let heading_y = self
            .wiki
            .heading_screen_y
            .lock()
            .ok()
            .and_then(|guard| guard.get(&block_index).copied());
        let Some(screen_y) = heading_y else {
            return;
        };
        let handle = self.scroll_handle("wiki-content-scroll");
        let viewport_top: f32 = handle.bounds().origin.y.into();
        let cur_offset_y: f32 = handle.offset().y.into();
        let max_offset_y: f32 = handle.max_offset().y.into();
        // `cur_offset_y <= 0`，标题在滚动内容中的静态偏移 = screen_y - viewport_top - cur_offset_y。
        let content_y = (screen_y - viewport_top - cur_offset_y - 12.0).max(0.0);
        let target = content_y.min(max_offset_y.max(0.0));
        handle.set_offset(point(px(0.0), px(-target)));
    }

    /// 顶部全维本地搜索下拉浮层（支持 ↑/↓/Enter 键盘选择、Tab 聚焦、外部点击关闭与窄窗自适应宽度）。
    fn render_wiki_omni_dropdown(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let res = &self.wiki.omni_results;
        let is_empty = res.symbols.is_empty() && res.pages.is_empty() && res.files.is_empty();
        let selected_flat = self.wiki.omni_selected_index;
        let mut flat_cursor = 0usize;
        let omni_handle = self.scroll_handle("wiki-omni-scroll");

        let mut content = div()
            .id("wiki-omni-scroll")
            .flex()
            .flex_col()
            .w_full()
            .max_h(px(400.0))
            .overflow_y_scroll()
            .track_scroll(&omni_handle)
            .gap(px(6.0))
            .p(px(10.0));

        if is_empty {
            content = content.child(
                div()
                    .py(px(16.0))
                    .text_center()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(khaslana::ui_i18n::text(if self.wiki.omni_loading {
                        messages::OMNI_SEARCHING
                    } else { messages::OMNI_NO_RESULTS })),
            );
        } else {
            if !res.symbols.is_empty() {
                content = content.child(
                    div()
                        .text_size(px(ui_theme::TYPE_META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(khaslana::ui_i18n::text(messages::OMNI_GROUP_SYMBOLS)),
                );
                for (idx, item) in res.symbols.iter().enumerate() {
                    let is_sel = flat_cursor == selected_flat;
                    flat_cursor += 1;
                    let qn = item.hit.qualified_name.clone();
                    let sub = item
                        .module_title
                        .as_deref()
                        .map(|t| format!("{}:{} · {t}", item.hit.file_path, item.hit.start_line))
                        .unwrap_or_else(|| format!("{}:{}", item.hit.file_path, item.hit.start_line));
                    content = content.child(
                        settings_content_button(
                            format!("wiki-omni-sym-{idx}"),
                            format!("{} ({sub})", item.hit.name),
                            if is_sel {
                                SettingsButtonTone::SelectedTab
                            } else {
                                SettingsButtonTone::Quiet
                            },
                            true,
                            cx,
                        )
                        .w_full()
                        .min_w(px(0.0))
                        .h_auto()
                        .px(px(8.0))
                        .py(px(6.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.wiki_open_symbol_lens(qn.clone(), true);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .min_w(px(0.0))
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .min_w(px(0.0))
                                        .child(
                                            div()
                                                .font_family("Consolas")
                                                .text_size(px(ui_theme::TYPE_BODY))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                                .truncate()
                                                .child(item.hit.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .font_family("Consolas")
                                                .text_size(px(ui_theme::TYPE_META))
                                                .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                                .truncate()
                                                .child(sub),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .font_family("Consolas")
                                        .text_size(px(10.0))
                                        .text_color(rgb(ui_theme::PRIMARY))
                                        .child(item.hit.label.clone()),
                                ),
                        ),
                    );
                }
            }
            if !res.pages.is_empty() {
                content = content.child(
                    div()
                        .pt(px(4.0))
                        .text_size(px(ui_theme::TYPE_META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(khaslana::ui_i18n::text(messages::OMNI_GROUP_PAGES)),
                );
                for (idx, p) in res.pages.iter().enumerate() {
                    let is_sel = flat_cursor == selected_flat;
                    flat_cursor += 1;
                    let slug = p.slug.clone();
                    content = content.child(
                        settings_content_button(
                            format!("wiki-omni-page-{idx}"),
                            p.title.clone(),
                            if is_sel {
                                SettingsButtonTone::SelectedTab
                            } else {
                                SettingsButtonTone::Quiet
                            },
                            true,
                            cx,
                        )
                        .w_full()
                        .min_w(px(0.0))
                        .h_auto()
                        .px(px(8.0))
                        .py(px(6.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.wiki_open_module_page(slug.clone(), true);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .w_full()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_size(px(ui_theme::TYPE_BODY))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                        .truncate()
                                        .child(p.title.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(ui_theme::TYPE_META))
                                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                        .truncate()
                                        .child(p.summary.clone()),
                                ),
                        ),
                    );
                }
            }
            if !res.files.is_empty() {
                content = content.child(
                    div()
                        .pt(px(4.0))
                        .text_size(px(ui_theme::TYPE_META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(khaslana::ui_i18n::text(messages::OMNI_GROUP_FILES)),
                );
                for (idx, f) in res.files.iter().enumerate() {
                    let is_sel = flat_cursor == selected_flat;
                    flat_cursor += 1;
                    let sym = f.first_symbol_qn.clone();
                    let mod_slug = f.module_slug.clone();
                    let sym_count_label = khaslana::ui_i18n::format(
                        messages::FILE_SYMBOL_COUNT,
                        &[("count", &f.symbol_count.to_string())],
                    );
                    content = content.child(
                        settings_content_button(
                            format!("wiki-omni-file-{idx}"),
                            format!("{} ({sym_count_label})", f.file_path),
                            if is_sel {
                                SettingsButtonTone::SelectedTab
                            } else {
                                SettingsButtonTone::Quiet
                            },
                            true,
                            cx,
                        )
                        .w_full()
                        .min_w(px(0.0))
                        .h_auto()
                        .px(px(8.0))
                        .py(px(5.0))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(qn) = sym.clone() {
                                this.wiki_open_symbol_lens(qn, true);
                            } else if let Some(slug) = mod_slug.clone() {
                                this.wiki_open_module_page(slug, true);
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex()
                                .w_full()
                                .min_w(px(0.0))
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .font_family("Consolas")
                                        .text_size(px(ui_theme::TYPE_BODY))
                                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                        .truncate()
                                        .child(f.file_path.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(ui_theme::TYPE_META))
                                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                        .child(sym_count_label),
                                ),
                        ),
                    );
                }
            }
        }

        div()
            .id("wiki-omni-dropdown")
            .absolute()
            .top(px(50.0))
            .left(px(16.0))
            .right(px(16.0))
            .max_w(px(520.0))
            .max_h(px(420.0))
            .rounded(px(ui_theme::RADIUS_NAV))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_STRONG))
            .bg(rgb(ui_theme::SURFACE_OVERLAY))
            .shadow(crate::ui::components::panel_shadow())
            .overflow_hidden()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(scrollable_frame_when(
                "wiki-omni-scroll",
                ScrollbarMode::Vertical,
                content.into_any_element(),
                omni_handle,
                !is_empty,
                cx,
            ))
    }

    fn render_module_deps_card(
        &self,
        page: &WikiPageRecord,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let graph = self.wiki.cluster_graph.as_ref()?;
        let bound: HashSet<&str> = page.cluster_ids.iter().map(String::as_str).collect();
        if bound.is_empty() {
            return None;
        }
        let mut inbound_slugs: Vec<(String, String)> = Vec::new();
        let mut outbound_slugs: Vec<(String, String)> = Vec::new();
        let mut seen_in = HashSet::new();
        let mut seen_out = HashSet::new();

        for c in graph.clusters.iter().filter(|c| bound.contains(c.id.as_str())) {
            for dep in &c.inbound_deps {
                if let Some(target_page) = self
                    .wiki
                    .pages
                    .iter()
                    .find(|p| p.slug != page.slug && p.cluster_ids.iter().any(|id| id == &dep.target_cluster_id))
                    && seen_in.insert(target_page.slug.clone())
                {
                    inbound_slugs.push((target_page.slug.clone(), target_page.title.clone()));
                }
            }
            for dep in &c.outbound_deps {
                if let Some(target_page) = self
                    .wiki
                    .pages
                    .iter()
                    .find(|p| p.slug != page.slug && p.cluster_ids.iter().any(|id| id == &dep.target_cluster_id))
                    && seen_out.insert(target_page.slug.clone())
                {
                    outbound_slugs.push((target_page.slug.clone(), target_page.title.clone()));
                }
            }
        }
        if inbound_slugs.is_empty() && outbound_slugs.is_empty() {
            return None;
        }

        let mut row = div().flex().flex_wrap().items_center().gap(px(6.0));
        if !inbound_slugs.is_empty() {
            row = row.child(
                div()
                    .text_size(px(ui_theme::TYPE_META))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(khaslana::ui_i18n::text(messages::DEPS_INBOUND)),
            );
            for (idx, (slug, title)) in inbound_slugs.into_iter().take(4).enumerate() {
                row = row.child(
                    settings_command_button(
                        format!("wiki-dep-in-{idx}"),
                        title,
                        SettingsButtonTone::Secondary,
                        true,
                        cx,
                    )
                    .h(px(24.0))
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_module_page(slug.clone(), true);
                        cx.notify();
                    })),
                );
            }
            row = row.child(
                div()
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child("→"),
            );
        }

        row = row.child(
            div()
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(ui_theme::RADIUS_XS))
                .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                .text_size(px(ui_theme::TYPE_META))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ui_theme::PRIMARY))
                .child(page.title.clone()),
        );

        if !outbound_slugs.is_empty() {
            row = row.child(
                div()
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child("→"),
            );
            row = row.child(
                div()
                    .text_size(px(ui_theme::TYPE_META))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(khaslana::ui_i18n::text(messages::DEPS_OUTBOUND)),
            );
            for (idx, (slug, title)) in outbound_slugs.into_iter().take(4).enumerate() {
                row = row.child(
                    settings_command_button(
                        format!("wiki-dep-out-{idx}"),
                        title,
                        SettingsButtonTone::Secondary,
                        true,
                        cx,
                    )
                    .h(px(24.0))
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_module_page(slug.clone(), true);
                        cx.notify();
                    })),
                );
            }
        }

        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(12.0))
                .rounded(px(ui_theme::RADIUS_MD))
                .border_1()
                .border_color(rgb(ui_theme::BORDER_MUTED))
                .bg(rgb(ui_theme::WB_SECTION_HEADER))
                .child(
                    div()
                        .text_size(px(ui_theme::TYPE_META))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::DEPS_SECTION_TITLE)),
                )
                .child(row),
        )
    }

    fn render_pending_page_skeleton(&self, page: &WikiPageRecord, cx: &mut Context<Self>) -> gpui::Div {
        let mut box_div = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(ui_theme::RADIUS_MD))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_SECTION_HEADER))
            .child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::PENDING_SKELETON_HINT)),
            );
        if !page.owned_files.is_empty() {
            let mut files = div().flex().flex_col().gap(px(2.0));
            for f in page.owned_files.iter().take(15) {
                files = files.child(
                    div()
                        .font_family("Consolas")
                        .text_size(px(ui_theme::TYPE_META))
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .child(format!("• {f}")),
                );
            }
            box_div = box_div.child(files);
        }
        if !page.focus_symbols.is_empty() {
            let mut syms = div().flex().flex_wrap().gap(px(6.0));
            for (idx, qn) in page.focus_symbols.iter().take(10).enumerate() {
                let target_qn = qn.clone();
                let short = qn.rsplit([':', '.']).next().unwrap_or(qn).to_string();
                syms = syms.child(
                    settings_command_button(
                        format!("wiki-pending-sym-{idx}"),
                        short,
                        SettingsButtonTone::Secondary,
                        self.wiki.snapshot.is_some(),
                        cx,
                    )
                    .h(px(24.0))
                    .min_w(px(0.0))
                    .px(px(8.0))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.wiki_open_symbol_lens(target_qn.clone(), true);
                        cx.notify();
                    })),
                );
            }
            box_div = box_div.child(syms);
        }
        box_div
    }

    // ── Wiki 模态确认弹窗渲染（挂接于 dialog_view.rs，统一走 close_dialog 恢复焦点） ──

    pub(crate) fn render_confirm_wiki_batch_dialog(
        &self,
        count: usize,
        stale_only: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let desc = khaslana::ui_i18n::format(
            messages::DIALOG_BATCH_DESC,
            &[("count", &count.to_string())],
        );
        self.dialog_panel(khaslana::ui_i18n::text(messages::DIALOG_BATCH_TITLE), cx)
            .child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .line_height(px(20.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(desc),
            )
            .child(
                dialog_actions()
                    .child(
                        settings_command_button(
                            "wiki-batch-cancel",
                            khaslana::ui_i18n::text(messages::DIALOG_CANCEL),
                            SettingsButtonTone::Secondary,
                            true,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_dialog();
                            cx.notify();
                        })),
                    )
                    .child(
                        settings_command_button(
                            "wiki-batch-confirm",
                            khaslana::ui_i18n::text(messages::DIALOG_BATCH_CONFIRM),
                            SettingsButtonTone::Primary,
                            true,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_dialog();
                            this.wiki_start_batch_queue(stale_only);
                            cx.notify();
                        })),
                    ),
            )
    }

    pub(crate) fn render_confirm_wiki_replan_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.dialog_panel(khaslana::ui_i18n::text(messages::DIALOG_REPLAN_TITLE), cx)
            .child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .line_height(px(20.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::DIALOG_REPLAN_DESC)),
            )
            .child(
                dialog_actions()
                    .child(
                        settings_command_button(
                            "wiki-replan-cancel",
                            khaslana::ui_i18n::text(messages::DIALOG_CANCEL),
                            SettingsButtonTone::Secondary,
                            true,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_dialog();
                            cx.notify();
                        })),
                    )
                    .child(
                        settings_command_button(
                            "wiki-replan-confirm",
                            khaslana::ui_i18n::text(messages::DIALOG_CONFIRM),
                            SettingsButtonTone::Primary,
                            true,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_dialog();
                            this.wiki_start_outline_and_overview();
                            cx.notify();
                        })),
                    ),
            )
    }

    pub(crate) fn render_confirm_wiki_clear_dialog(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.dialog_panel(khaslana::ui_i18n::text(messages::DIALOG_CLEAR_TITLE), cx)
            .child(
                div()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .line_height(px(20.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(khaslana::ui_i18n::text(messages::DIALOG_CLEAR_DESC)),
            )
            .child(
                dialog_actions()
                    .child(
                        settings_command_button(
                            "wiki-clear-cancel",
                            khaslana::ui_i18n::text(messages::DIALOG_CANCEL),
                            SettingsButtonTone::Secondary,
                            true,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_dialog();
                            cx.notify();
                        })),
                    )
                    .child(self.danger_button(
                        khaslana::ui_i18n::text(messages::DIALOG_CLEAR_CONFIRM),
                        !self.busy,
                        |this, _, _| {
                            this.close_dialog();
                            this.wiki_clear_repo_data();
                        },
                        cx,
                    )),
            )
    }

    pub(crate) fn render_confirm_wiki_symbol_dive_dialog(
        &self,
        symbol_name: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let desc = khaslana::ui_i18n::format(
            messages::DIALOG_AUTHORIZE_SYMBOL_DESC,
            &[("symbol", symbol_name)],
        );
        self.dialog_panel(
            khaslana::ui_i18n::text(messages::DIALOG_AUTHORIZE_SYMBOL_TITLE),
            cx,
        )
        .child(
            div()
                .text_size(px(ui_theme::TYPE_BODY))
                .line_height(px(20.0))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .child(desc),
        )
        .child(
            dialog_actions()
                .child(
                    settings_command_button(
                        "wiki-sym-auth-cancel",
                        khaslana::ui_i18n::text(messages::DIALOG_CANCEL),
                        SettingsButtonTone::Secondary,
                        true,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_dialog();
                        cx.notify();
                    })),
                )
                .child(
                    settings_command_button(
                        "wiki-sym-auth-confirm",
                        khaslana::ui_i18n::text(messages::DIALOG_CONFIRM),
                        SettingsButtonTone::Primary,
                        true,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.close_dialog();
                        if let Some(lens) = this.wiki.symbol_lens.clone() {
                            this.wiki_start_symbol_ai_dive(lens);
                        }
                        cx.notify();
                    })),
                ),
        )
    }
}

fn wiki_banner(bg: u32, border: u32, fg: u32, text: String) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(12.0))
        .py(px(7.0))
        .rounded(px(ui_theme::RADIUS_MD))
        .border_1()
        .border_color(rgb(border))
        .bg(rgb(bg))
        .text_size(px(ui_theme::TYPE_BODY))
        .text_color(rgb(fg))
        .child(div().flex_1().min_w(px(0.0)).child(text))
}

fn render_cluster_skeleton_card(cluster: &ModuleCluster, cx: &mut Context<RepositoryView>) -> gpui::Div {
    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(12.0))
        .rounded(px(ui_theme::RADIUS_MD))
        .border_1()
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .bg(rgb(ui_theme::WB_PANEL))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(ui_theme::TYPE_TITLE))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .child(cluster.suggested_name.clone()),
                )
                .child(
                    div()
                        .font_family("Consolas")
                        .text_size(px(ui_theme::TYPE_META))
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .child(khaslana::ui_i18n::format(
                            messages::CLUSTER_FILE_SYM_FULL,
                            &[
                                ("files", &cluster.file_count.to_string()),
                                ("symbols", &cluster.symbol_count.to_string()),
                            ],
                        )),
                ),
        );

    let highlights: Vec<String> = cluster
        .hub_symbols
        .iter()
        .chain(cluster.key_types.iter())
        .take(5)
        .cloned()
        .collect();
    if !highlights.is_empty() {
        let mut row = div().flex().flex_wrap().gap(px(6.0));
        for (idx, qn) in highlights.into_iter().enumerate() {
            let short = qn.rsplit([':', '.']).next().unwrap_or(&qn).to_string();
            row = row.child(
                settings_command_button(
                    format!("wiki-skel-{}-{idx}", cluster.id),
                    short,
                    SettingsButtonTone::Secondary,
                    true,
                    cx,
                )
                .h(px(24.0))
                .min_w(px(0.0))
                .px(px(8.0))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wiki_open_symbol_lens(qn.clone(), true);
                    cx.notify();
                })),
            );
        }
        card = card.child(row);
    }
    card
}

fn wiki_page_status_badge(
    status: WikiPageStatus,
    is_running: bool,
    staleness: &PageStaleness,
) -> (&'static str, u32, u32) {
    if is_running || status == WikiPageStatus::Generating {
        return (
            khaslana::ui_i18n::text(messages::STATUS_GENERATING),
            ui_theme::PRIMARY_SUBTLE,
            ui_theme::PRIMARY,
        );
    }
    if status == WikiPageStatus::Pending {
        return (
            khaslana::ui_i18n::text(messages::STATUS_PENDING),
            ui_theme::SURFACE_SUNKEN,
            ui_theme::CONTENT_TERTIARY,
        );
    }
    if status == WikiPageStatus::Failed {
        return (
            khaslana::ui_i18n::text(messages::STATUS_FAILED),
            ui_theme::FEEDBACK_ERROR_BG,
            ui_theme::FEEDBACK_ERROR_TEXT,
        );
    }
    match staleness {
        PageStaleness::Direct { .. } => (
            khaslana::ui_i18n::text(messages::STALE_DIRECT),
            ui_theme::FEEDBACK_WARNING_BG,
            ui_theme::FEEDBACK_WARNING_TEXT,
        ),
        PageStaleness::Indirect { .. } => (
            khaslana::ui_i18n::text(messages::STALE_INDIRECT),
            ui_theme::FEEDBACK_WARNING_BG,
            ui_theme::FEEDBACK_WARNING_TEXT,
        ),
        PageStaleness::BaseUnavailable { .. } => (
            khaslana::ui_i18n::text(messages::STALE_BASE_UNAVAILABLE),
            ui_theme::FEEDBACK_ERROR_BG,
            ui_theme::FEEDBACK_ERROR_TEXT,
        ),
        PageStaleness::Touched { .. } => (
            khaslana::ui_i18n::text(messages::STALE_TOUCHED),
            ui_theme::SURFACE_SUNKEN,
            ui_theme::CONTENT_SECONDARY,
        ),
        PageStaleness::Fresh => (
            khaslana::ui_i18n::text(messages::STATUS_READY),
            ui_theme::COLOR_SUCCESS,
            ui_theme::COLOR_SUCCESS_FOREGROUND,
        ),
    }
}

fn symbol_kind_colors(label: &str) -> (u32, u32) {
    match label {
        "Struct" | "Class" | "Enum" | "Type" => (ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY),
        "Function" | "Method" => (ui_theme::FEEDBACK_INFO_BG, ui_theme::FEEDBACK_INFO_TEXT),
        _ => (ui_theme::COLOR_SUCCESS, ui_theme::COLOR_SUCCESS_FOREGROUND),
    }
}

fn short_symbol_label(label: &str) -> &'static str {
    match label {
        "Struct" => "struct",
        "Class" => "class",
        "Interface" => "iface",
        "Trait" => "trait",
        "Enum" => "enum",
        "Function" => "fn",
        "Method" => "fn",
        "Type" => "type",
        _ => "sym",
    }
}

/// 左栏 `uniform_list` 虚拟化列表行模型。
#[derive(Clone, Debug)]
enum WikiLeftVirtualRow {
    ClusterPreview {
        id: String,
        name: String,
        file_count: usize,
        symbol_count: usize,
    },
    OutlinePage {
        slug: String,
        title: String,
        indented: bool,
        selected: bool,
        badge_text: &'static str,
        badge_bg: u32,
        badge_fg: u32,
    },
    SymbolFileHeader {
        file_path: String,
        symbol_count: usize,
        collapsed: bool,
    },
    SymbolLeaf {
        qualified_name: String,
        name: String,
        label: String,
        has_ai_note: bool,
    },
}

/// 文档流内联加载提示卡（支持可选 `(done, total)` 建库进度条，替代绝对定位避免飞出滚动容器）。
fn wiki_inline_loading_card(
    message: impl Into<gpui::SharedString>,
    progress: Option<(usize, usize)>,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .min_w(px(280.0))
        .max_w(px(460.0))
        .px(px(16.0))
        .py(px(12.0))
        .rounded(px(ui_theme::RADIUS_MD))
        .border_1()
        .border_color(rgb(ui_theme::FEEDBACK_INFO_BORDER))
        .bg(rgb(ui_theme::WB_PANEL))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(px(ui_theme::TYPE_BODY))
                .text_color(rgb(ui_theme::PRIMARY))
                .child(
                    div()
                        .flex_none()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(rgb(ui_theme::PROGRESS_FILL)),
                )
                .child(div().min_w(px(0.0)).truncate().child(message.into())),
        )
        .when_some(progress, |this, (done, total)| {
            this.child(linear_progress_bar(done.min(total.max(1)), total.max(1)))
        })
}


#[cfg(test)]
#[path = "tests/wiki_view.rs"]
mod tests;

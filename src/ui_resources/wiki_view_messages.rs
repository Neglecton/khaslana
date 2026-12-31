//! Code Wiki 视图独立的双语语义消息资源；用户数据仅通过具名参数传入。
use khaslana::ui_i18n::UiMessage;

pub const RECHECK_INDEX: UiMessage = UiMessage::new("views.wiki_view.recheck_index", "重新检查代码索引", "Check the code index again");
pub const TITLE: UiMessage = UiMessage::new("views.wiki_view.title", "Code Wiki", "Code Wiki");
pub const OPEN_REPO_FIRST: UiMessage = UiMessage::new(
    "views.wiki_view.open_repo_first",
    "请先打开一个本地 Git 仓库以查看或生成 Code Wiki。",
    "Open a local Git repository first to browse or generate its Code Wiki.",
);
pub const SEARCH_PLACEHOLDER: UiMessage = UiMessage::new(
    "views.wiki_view.search_placeholder",
    "搜 Wiki 章节、类名、方法或文件…",
    "Search Wiki pages, classes, methods, or files…",
);
pub const NARROW_TAB_NAV: UiMessage = UiMessage::new("views.wiki_view.narrow_tab_nav", "导航", "Navigation");
pub const NARROW_TAB_DOC: UiMessage = UiMessage::new("views.wiki_view.narrow_tab_doc", "文档", "Doc");
pub const FILTER_ALL: UiMessage = UiMessage::new("views.wiki_view.filter_all", "全部", "All");

pub const LOADING_INDEX_AND_CLUSTER: UiMessage = UiMessage::new(
    "views.wiki_view.loading_index_and_cluster",
    "正在准备提交快照索引并执行本地图谱聚类（0 Token）…",
    "Preparing commit snapshot index and running local graph clustering (0 Token)…",
);
pub const LOADING_SYMBOL_LENS: UiMessage = UiMessage::new(
    "views.wiki_view.loading_symbol_lens",
    "正在加载符号聚焦视图…",
    "Loading symbol focus view…",
);
pub const QUEUED_FOR_WIKI_POOL: UiMessage = UiMessage::new(
    "views.wiki_view.queued_for_wiki_pool",
    "已排队，等待 Wiki 任务开始…",
    "Queued, waiting for the Wiki task to start…",
);
pub const PLAN_RUNNING: UiMessage = UiMessage::new("views.wiki_view.plan_running", "正在核实项目资料并规划知识目录", "Checking project sources and planning the knowledge tree");
pub const APPLY_RUNNING: UiMessage = UiMessage::new("views.wiki_view.apply_running", "正在校验并应用知识目录", "Validating and applying the knowledge tree");
pub const SAVE_RUNNING: UiMessage = UiMessage::new("views.wiki_view.save_running", "正在保存目录设置", "Saving directory settings");
pub const OVERVIEW_RUNNING: UiMessage = UiMessage::new("views.wiki_view.overview_running", "正在生成架构总览", "Generating the architecture overview");
pub const PAGE_RUNNING: UiMessage = UiMessage::new("views.wiki_view.page_running", "正在生成页面「{title}」", "Generating page “{title}”");
pub const SYMBOL_RUNNING: UiMessage = UiMessage::new("views.wiki_view.symbol_running", "正在解读符号 {name}", "Explaining symbol {name}");
pub const FILE_RUNNING: UiMessage = UiMessage::new("views.wiki_view.file_running", "正在解读文件 {path}", "Explaining file {path}");
pub const JOB_ELAPSED: UiMessage = UiMessage::new("views.wiki_view.job_elapsed", "已用时 {seconds} 秒", "Elapsed {seconds}s");
pub const JOB_WAITING: UiMessage = UiMessage::new("views.wiki_view.job_waiting", "等待模型响应 · {seconds} 秒", "Waiting for the model · {seconds}s");
pub const JOB_THINKING: UiMessage = UiMessage::new("views.wiki_view.job_thinking", "AI 正在思考 · 已接收 {chars} 字符 · {seconds} 秒", "AI thinking · {chars} characters · {seconds}s");
pub const JOB_RECEIVING: UiMessage = UiMessage::new("views.wiki_view.job_receiving", "正在接收正文 · {chars} 字符 · 本次请求 {seconds} 秒", "Receiving text · {chars} characters · {seconds}s this request");
pub const JOB_RECEIVING_PLAN: UiMessage = UiMessage::new("views.wiki_view.job_receiving_plan", "正在接收模型回复 · {chars} 字符 · {seconds} 秒", "Receiving model response · {chars} characters · {seconds}s");
pub const JOB_STAGE_QUEUED: UiMessage = UiMessage::new("views.wiki_view.job_stage_queued", "排队中", "Queued");
pub const JOB_STAGE_WORKING: UiMessage = UiMessage::new("views.wiki_view.job_stage_working", "分析中", "Working");
pub const JOB_STAGE_WAITING: UiMessage = UiMessage::new("views.wiki_view.job_stage_waiting", "等待响应", "Waiting");
pub const JOB_STAGE_THINKING: UiMessage = UiMessage::new("views.wiki_view.job_stage_thinking", "思考中", "Thinking");
pub const JOB_STAGE_RECEIVING: UiMessage = UiMessage::new("views.wiki_view.job_stage_receiving", "接收中", "Receiving");
pub const JOB_STAGE_CANCELLING: UiMessage = UiMessage::new("views.wiki_view.job_stage_cancelling", "取消中", "Cancelling");
pub const JOB_OPEN_TARGET: UiMessage = UiMessage::new("views.wiki_view.job_open_target", "查看当前页", "View active page");
pub const TOOL_QUERY: UiMessage = UiMessage::new("views.wiki_view.tool_query", "最近的工具查询 · {query}", "Latest tool query · {query}");
pub const RECENT_ACTIVITY_TITLE: UiMessage = UiMessage::new("views.wiki_view.recent_activity_title", "最近查证轨迹", "Recent investigation steps");
pub const LEFT_TREE_UNPLANNED_TITLE: UiMessage = UiMessage::new("views.wiki_view.left_tree_unplanned_title", "尚未规划知识目录", "Knowledge directory not planned yet");
pub const LEFT_TREE_UNPLANNED_DESC: UiMessage = UiMessage::new("views.wiki_view.left_tree_unplanned_desc", "可先按目录策略生成预览，确认后再按需撰写各页文档。也可切换到「工程目录」免费浏览代码结构。", "Preview a knowledge directory by strategy first, then generate pages on demand. You can also switch to Project to browse code freely.");
pub const LEFT_TREE_FILTER_EMPTY: UiMessage = UiMessage::new("views.wiki_view.left_tree_filter_empty", "当前筛选条件下没有匹配页面", "No pages match the current filter");
pub const LEFT_TREE_CLEAR_FILTER: UiMessage = UiMessage::new("views.wiki_view.left_tree_clear_filter", "清除筛选", "Clear filter");
pub const PENDING_CANDIDATE_FILES: UiMessage = UiMessage::new("views.wiki_view.pending_candidate_files", "规划关联的参考源码（生成时将逐一核实）：", "Planned candidate source files (verified during generation):");
pub const PENDING_EMPTY_ACTION_HINT: UiMessage = UiMessage::new("views.wiki_view.pending_empty_action_hint", "此页尚未生成正文，点击下方按钮立即由 AI 查证源码并撰写。", "This page has not been generated yet. Click below to investigate source code and write it with AI.");
pub const FINALIZING: UiMessage = UiMessage::new("views.wiki_view.finalizing", "正在整理生成结果", "Finalizing results");
pub const WAITING_FOR_BODY: UiMessage = UiMessage::new("views.wiki_view.waiting_for_body", "正在收集证据或等待模型返回正文。", "Gathering evidence or waiting for the model to return text.");
pub const SHOWING_PREVIOUS: UiMessage = UiMessage::new("views.wiki_view.showing_previous", "正在收集证据或等待新正文，当前显示上一版。", "Gathering evidence or waiting for new text. The previous version is shown below.");
pub const STREAMING_TAIL_NOTE: UiMessage = UiMessage::new("views.wiki_view.streaming_tail_note", "仅预览最近收到的正文，保存并校验后可查看全文和跳转。", "Previewing the latest text only. Full text and links will be available after verification and saving.");
pub const CANCELLING_JOB: UiMessage = UiMessage::new(
    "views.wiki_view.cancelling_job",
    "正在取消当前生成轮次…",
    "Cancelling current generation round…",
);
pub const ONBOARDING_BADGE: UiMessage = UiMessage::new(
    "views.wiki_view.onboarding_badge",
    "0 Token 本地分析完成",
    "0-Token Local Analysis Ready",
);
pub const ONBOARDING_TITLE: UiMessage = UiMessage::new(
    "views.wiki_view.onboarding_title",
    "已提取 {clusters} 个核心模块骨架（{files} 个文件 · {symbols} 个符号）",
    "Extracted {clusters} module clusters ({files} files · {symbols} symbols)",
);
pub const ONBOARDING_WITH_NOTES: UiMessage = UiMessage::new(
    "views.wiki_view.onboarding_with_notes",
    "已有解读会保留。预览目录后可以按需生成页面。",
    "Existing notes are preserved. Preview the tree and generate pages as needed.",
);
pub const ONBOARDING_DESC: UiMessage = UiMessage::new(
    "views.wiki_view.onboarding_desc",
    "选择目录策略和分析范围，点击「AI 规划预览」即可使用已配置的模型生成目录草稿。",
    "Choose a strategy and scope, then select “Preview with AI” to draft a directory using the configured model.",
);
pub const ONBOARDING_CTA: UiMessage = UiMessage::new(
    "views.wiki_view.onboarding_cta",
    "规划知识目录",
    "Plan knowledge tree",
);
pub const AI_NOT_CONFIGURED_HINT: UiMessage = UiMessage::new(
    "views.wiki_view.ai_not_configured_hint",
    "尚未配置 AI 连接：你仍可免费浏览本地模块骨架、搜索并查看任意类/方法的 0 Token 聚焦视图。配置 AI 后可解锁自然语言文档撰写。",
    "AI is not configured yet: you can still browse local clusters and 0-Token Symbol Wiki Views freely. Configure AI to unlock documentation generation.",
);
pub const OPEN_AI_SETTINGS: UiMessage = UiMessage::new(
    "views.wiki_view.open_ai_settings",
    "前往 AI 设置",
    "Open AI Settings",
);

pub const GENERATE_ALL: UiMessage = UiMessage::new("views.wiki_view.generate_all", "生成全部 ({count})", "Generate All ({count})");
pub const UPDATE_STALE: UiMessage = UiMessage::new("views.wiki_view.update_stale", "更新过期页 ({count})", "Update Stale ({count})");
pub const REPLAN_OUTLINE: UiMessage = UiMessage::new("views.wiki_view.replan_outline", "重新规划大纲", "Replan Outline");
pub const CLEAR_WIKI: UiMessage = UiMessage::new("views.wiki_view.clear_wiki", "清除 Wiki 数据", "Clear Wiki Data");
pub const CANCEL_QUEUE: UiMessage = UiMessage::new("views.wiki_view.cancel_queue", "取消", "Cancel");
pub const GENERATE_PAGE: UiMessage = UiMessage::new("views.wiki_view.generate_page", "生成本页", "Generate Page");
pub const INCREMENTAL_UPDATE: UiMessage = UiMessage::new("views.wiki_view.incremental_update", "增量更新", "Incremental Update");
pub const FULL_REWRITE: UiMessage = UiMessage::new("views.wiki_view.full_rewrite", "完全重写", "Full Rewrite");
pub const COPY_MARKDOWN: UiMessage = UiMessage::new("views.wiki_view.copy_markdown", "复制 Markdown", "Copy Markdown");
pub const COPIED_MARKDOWN: UiMessage = UiMessage::new("views.wiki_view.copied_markdown", "已复制本页 Markdown", "Copied page Markdown");
pub const RETRY_PAGE: UiMessage = UiMessage::new("views.wiki_view.retry_page", "重试生成", "Retry");

pub const STATUS_PENDING: UiMessage = UiMessage::new("views.wiki_view.status_pending", "未生成", "Pending");
pub const STATUS_GENERATING: UiMessage = UiMessage::new("views.wiki_view.status_generating", "生成中", "Generating");
pub const STATUS_READY: UiMessage = UiMessage::new("views.wiki_view.status_ready", "最新", "Fresh");
pub const STATUS_FAILED: UiMessage = UiMessage::new("views.wiki_view.status_failed", "失败", "Failed");
pub const STALE_DIRECT: UiMessage = UiMessage::new("views.wiki_view.stale_direct", "直接过期", "Direct Stale");
pub const STALE_INDIRECT: UiMessage = UiMessage::new("views.wiki_view.stale_indirect", "关联过期", "Indirect Stale");
pub const STALE_TOUCHED: UiMessage = UiMessage::new("views.wiki_view.stale_touched", "轻度波及", "Touched");
pub const STALE_BASE_UNAVAILABLE: UiMessage = UiMessage::new("views.wiki_view.stale_base_unavailable", "基准不可达", "Base Missing");

pub const BRANCH_MISMATCH_BANNER: UiMessage = UiMessage::new(
    "views.wiki_view.branch_mismatch_banner",
    "分支已切换：当前文档基于 {wiki_branch}@{wiki_oid}，当前分支为 {current_branch}@{current_oid}（差异 {files} 个文件）",
    "Branch switched: Wiki is based on {wiki_branch}@{wiki_oid}, current branch is {current_branch}@{current_oid} ({files} changed files)",
);
pub const SYNC_TO_CURRENT_BRANCH: UiMessage = UiMessage::new(
    "views.wiki_view.sync_to_current_branch",
    "同步到当前分支",
    "Sync to Branch",
);
pub const BRANCH_MISMATCH_GUARD_ERROR: UiMessage = UiMessage::new(
    "views.wiki_view.branch_mismatch_guard_error",
    "当前分支与 Wiki 记录分支不一致，请先点击横幅中的「同步到当前分支」或「重新规划大纲」。",
    "Current branch differs from the Wiki branch; click Sync to Branch or Replan Outline first.",
);
pub const OUTLINE_DRIFT_BANNER: UiMessage = UiMessage::new(
    "views.wiki_view.outline_drift_banner",
    "仓库结构变化较大（+{added} / -{removed} 个代码文件），建议重新规划大纲。",
    "Repository structure drifted (+{added} / -{removed} code files); consider replanning the outline.",
);
pub const LANGUAGE_MISMATCH_BANNER: UiMessage = UiMessage::new(
    "views.wiki_view.language_mismatch_banner",
    "此仓库的 Wiki 文档使用 {doc_lang}，切换界面语言不会改写已有文档。",
    "Wiki documents use {doc_lang}. Changing the interface language keeps existing documents intact.",
);
pub const WORKTREE_DIRTY_NOTE: UiMessage = UiMessage::new(
    "views.wiki_view.worktree_dirty_note",
    "工作区存在未提交修改，文档仅反映最新提交快照。",
    "Uncommitted worktree changes exist; documentation reflects the latest commit snapshot.",
);
pub const GIT_OP_PAUSED_BANNER: UiMessage = UiMessage::new(
    "views.wiki_view.git_op_paused_banner",
    "当前正在进行合并或变基操作，已暂停 Wiki 自动标脏与生成。",
    "Merge or rebase in progress; Wiki staleness check and generation are paused.",
);

pub const STALE_DIRECT_DETAIL: UiMessage = UiMessage::new(
    "views.wiki_view.stale_direct_detail",
    "正文引文或所属核心文件受提交影响：{files}",
    "Cited lines or core module files changed: {files}",
);
pub const STALE_INDIRECT_DETAIL: UiMessage = UiMessage::new(
    "views.wiki_view.stale_indirect_detail",
    "引用符号的 1 跳调用关联发生变更：{symbols}",
    "1-hop callers/callees changed for cited symbols: {symbols}",
);
pub const STALE_BASE_LOST_DETAIL: UiMessage = UiMessage::new(
    "views.wiki_view.stale_base_lost_detail",
    "基准提交 {commit} 已因 rebase 或 GC 不可达，源码跳转已禁用，请点击「完全重写」。",
    "Baseline commit {commit} is unreachable after rebase/GC; source jump disabled. Run Full Rewrite.",
);
pub const STREAMING_PREVIEW_NOTE: UiMessage = UiMessage::new(
    "views.wiki_view.streaming_preview_note",
    "生成中 · 实时流式预览（引文校验落盘后启用点击跳转）",
    "Generating · Live preview (links unlock after citation verification)",
);

pub const KIND_OVERVIEW: UiMessage = UiMessage::new("views.wiki_view.kind_overview", "架构总览", "OVERVIEW");
pub const KIND_MODULE: UiMessage = UiMessage::new("views.wiki_view.kind_module", "核心模块", "MODULE");
pub const DEPS_SECTION_TITLE: UiMessage = UiMessage::new(
    "views.wiki_view.deps_section_title",
    "模块上下游依赖（源自本地代码图谱）",
    "Module Dependencies (Local Code Graph)",
);
pub const DEPS_INBOUND: UiMessage = UiMessage::new("views.wiki_view.deps_inbound", "上游调用", "Callers");
pub const DEPS_OUTBOUND: UiMessage = UiMessage::new("views.wiki_view.deps_outbound", "下游依赖", "Deps");
pub const VERIFIED_SOURCES_TITLE: UiMessage = UiMessage::new(
    "views.wiki_view.verified_sources_title",
    "本页源码证据（Verified Sources · 支持键盘跳转）",
    "Verified Sources (Keyboard Accessible)",
);
pub const TOC_TITLE: UiMessage = UiMessage::new("views.wiki_view.toc_title", "本页目录", "On This Page");
pub const KEY_SYMBOLS_TITLE: UiMessage = UiMessage::new("views.wiki_view.key_symbols_title", "本页核心符号", "Key Symbols");
pub const PENDING_SKELETON_HINT: UiMessage = UiMessage::new(
    "views.wiki_view.pending_skeleton_hint",
    "该章节尚未生成自然语言文档。下方为阶段 1 本地代码图谱提取的模块骨架（0 Token）：",
    "This page has not been generated yet. Local Phase-1 graph skeleton (0 Token):",
);

pub const SYMBOL_OPEN_SOURCE: UiMessage = UiMessage::new("views.wiki_view.symbol_open_source", "打开源码 :L{line}", "Open Source :L{line}");
pub const SYMBOL_AI_DEEP_DIVE: UiMessage = UiMessage::new("views.wiki_view.symbol_ai_deep_dive", "AI 深度解读此符号", "AI Deep Dive");
pub const SYMBOL_AI_REFRESH: UiMessage = UiMessage::new("views.wiki_view.symbol_ai_refresh", "刷新 AI 解读", "Refresh AI Dive");
pub const SYMBOL_ZERO_TOKEN_BADGE: UiMessage = UiMessage::new("views.wiki_view.symbol_zero_token_badge", "0 Token 图谱实时视图", "0-Token Graph View");
pub const SYMBOL_AI_CARD_TITLE: UiMessage = UiMessage::new(
    "views.wiki_view.symbol_ai_card_title",
    "AI 深度设计解读（本地缓存 · 下游全链分析）",
    "AI Deep Design Note (Cached · Full Downstream Dive)",
);
pub const SYMBOL_AI_PROMPT_HINT: UiMessage = UiMessage::new(
    "views.wiki_view.symbol_ai_prompt_hint",
    "可按需解读符号及下游调用，结果缓存在本机。当前上限为 {rounds} 轮、{calls} 次调用、累计 {chars} 个工具结果字符。",
    "Explore this symbol and its downstream calls. Results are cached locally. Current limits are {rounds} rounds, {calls} calls and {chars} total tool-result characters.",
);
pub const SYMBOL_CALL_GRAPH_TITLE: UiMessage = UiMessage::new(
    "views.wiki_view.symbol_call_graph_title",
    "交互式 1 跳调用拓扑（点击任意节点继续下钻）",
    "Interactive 1-Hop Call Graph (Click Any Node to Drill Down)",
);
pub const SYMBOL_CALLERS: UiMessage = UiMessage::new("views.wiki_view.symbol_callers", "被谁调用 ({count})", "Callers ({count})");
pub const SYMBOL_CALLEES: UiMessage = UiMessage::new("views.wiki_view.symbol_callees", "调用了谁 ({count})", "Callees ({count})");
pub const SYMBOL_NO_CALLERS: UiMessage = UiMessage::new("views.wiki_view.symbol_no_callers", "无上游调用（入口）", "No inbound callers");
pub const SYMBOL_NO_CALLEES: UiMessage = UiMessage::new("views.wiki_view.symbol_no_callees", "底层叶子实现", "Leaf implementation");
pub const SYMBOL_MEMBERS_TITLE: UiMessage = UiMessage::new("views.wiki_view.symbol_members_title", "成员方法（点击下钻）", "Member Methods (Click to Inspect)");
pub const SYMBOL_MODULE_EXCERPT: UiMessage = UiMessage::new("views.wiki_view.symbol_module_excerpt", "所属模块文档：《{title}》", "Module Doc: {title}");
pub const SYMBOL_READ_FULL_MODULE: UiMessage = UiMessage::new("views.wiki_view.symbol_read_full_module", "阅读完整模块文档 →", "Read Module Doc →");
pub const SYMBOL_NAV_BACK: UiMessage = UiMessage::new("views.wiki_view.symbol_nav_back", "后退", "Back");
pub const SYMBOL_TREE_EMPTY: UiMessage = UiMessage::new("views.wiki_view.symbol_tree_empty", "当前快照暂无可浏览的 AST 符号", "No AST symbols available in current snapshot");

pub const OMNI_GROUP_FILES: UiMessage = UiMessage::new("views.wiki_view.omni_group_files", "源码文件", "Source Files");
pub const OMNI_SEARCHING: UiMessage = UiMessage::new("views.wiki_view.omni_searching", "正在搜索…", "Searching…");
pub const OMNI_NO_RESULTS: UiMessage = UiMessage::new("views.wiki_view.omni_no_results", "未找到匹配的符号、章节或文件", "No matching symbols, pages, or files");

pub const DIALOG_BATCH_TITLE: UiMessage = UiMessage::new("views.wiki_view.dialog_batch_title", "确认批量生成 Wiki 页面", "Confirm Batch Wiki Generation");
pub const DIALOG_BATCH_DESC: UiMessage = UiMessage::new(
    "views.wiki_view.dialog_batch_desc",
    "将依次生成 {count} 个页面。每页最多 {rounds} 轮、{calls} 次调用、累计 {chars} 个工具结果字符。每完成一页自动保存，取消后保留已完成的页面。",
    "Generate {count} pages in sequence. Each page allows up to {rounds} rounds, {calls} calls and {chars} total tool-result characters. Completed pages are saved even if you cancel.",
);
pub const DIALOG_BATCH_CONFIRM: UiMessage = UiMessage::new("views.wiki_view.dialog_batch_confirm", "开始串行生成", "Start Serial Queue");
pub const DIALOG_CLEAR_TITLE: UiMessage = UiMessage::new("views.wiki_view.dialog_clear_title", "确认清除本仓库 Wiki 数据", "Confirm Clearing Wiki Data");
pub const DIALOG_CLEAR_DESC: UiMessage = UiMessage::new(
    "views.wiki_view.dialog_clear_desc",
    "将删除本仓库的本地 wiki.db 并清理未被引用的提交快照，不会修改 Git 仓库中的任何文件。",
    "Deletes this repository's local wiki.db and prunes unreferenced commit snapshots. Your Git repository files will not be modified.",
);
pub const DIALOG_CLEAR_CONFIRM: UiMessage = UiMessage::new(
    "views.wiki_view.dialog_clear_confirm",
    "确认清除",
    "Clear Data",
);
pub const DIALOG_CANCEL: UiMessage = UiMessage::new("views.wiki_view.dialog_cancel", "取消", "Cancel");

pub const CLUSTER_FILE_SYM_FULL: UiMessage = UiMessage::new(
    "views.wiki_view.cluster_file_sym_full",
    "{files} 个文件 · {symbols} 个符号",
    "{files} files · {symbols} symbols",
);
pub const FILE_SYMBOL_COUNT: UiMessage = UiMessage::new(
    "views.wiki_view.file_symbol_count",
    "{count} 符号",
    "{count} sym",
);

pub const BATCH_PAUSED_FAILURES: UiMessage = UiMessage::new(
    "views.wiki_view.batch_paused_failures",
    "连续失败 {count} 页，已自动暂停剩余队列，请检查模型配额或网络后重试",
    "Paused remaining queue after {count} consecutive failures; check API quota or network and retry",
);
pub const WIKI_CLEARED_TOAST: UiMessage = UiMessage::new(
    "views.wiki_view.wiki_cleared_toast",
    "已清除本仓库 Wiki 数据并回收 {pruned} 个过期快照",
    "Cleared repository Wiki data and pruned {pruned} old snapshots",
);
pub const QUEUE_PROGRESS_TEXT: UiMessage = UiMessage::new(
    "views.wiki_view.queue_progress_text",
    "正在生成 ({current}/{total})：{title}",
    "Generating ({current}/{total}): {title}",
);

pub const FIND_IN_PAGE_PLACEHOLDER: UiMessage = UiMessage::new(
    "views.wiki_view.find_in_page_placeholder",
    "在当前文档中查找…",
    "Find in current page…",
);
pub const FIND_IN_PAGE_TOOLTIP: UiMessage = UiMessage::new(
    "views.wiki_view.find_in_page_tooltip",
    "在当前 Wiki 文档中查找（Ctrl+F）",
    "Find in current Wiki page (Ctrl+F)",
);
pub const FIND_MATCH_COUNTER: UiMessage = UiMessage::new(
    "views.wiki_view.find_match_counter",
    "{current}/{total}",
    "{current}/{total}",
);
pub const FIND_NO_MATCHES: UiMessage =
    UiMessage::new("views.wiki_view.find_no_matches", "无匹配", "No matches");
pub const FIND_CASE_SENSITIVE: UiMessage = UiMessage::new(
    "views.wiki_view.find_case_sensitive",
    "区分大小写",
    "Match case",
);
pub const FIND_PREV_MATCH: UiMessage = UiMessage::new(
    "views.wiki_view.find_prev_match",
    "上一处匹配（Shift+Enter）",
    "Previous match (Shift+Enter)",
);
pub const FIND_NEXT_MATCH: UiMessage = UiMessage::new(
    "views.wiki_view.find_next_match",
    "下一处匹配（Enter）",
    "Next match (Enter)",
);
pub const FIND_CLOSE: UiMessage = UiMessage::new(
    "views.wiki_view.find_close",
    "关闭页内查找（Esc）",
    "Close find bar (Esc)",
);
pub const CODE_COPIED: UiMessage = UiMessage::new(
    "views.wiki_view.code_copied",
    "已复制代码块",
    "Copied code block",
);
pub const EXPORT_MARKDOWN: UiMessage = UiMessage::new(
    "views.wiki_view.export_markdown",
    "导出 Markdown",
    "Export Markdown",
);
pub const EXPORT_FOLDER_TITLE: UiMessage = UiMessage::new(
    "views.wiki_view.export_folder_title",
    "选择父目录，导出时将新建独立的 Wiki 文件夹",
    "Choose a parent folder for a new Wiki export folder",
);
pub const EXPORT_SUCCESS_TOAST: UiMessage = UiMessage::new(
    "views.wiki_view.export_success_toast",
    "已导出 {pages} 个章节与 {symbols} 条符号解读到 {dir}",
    "Exported {pages} pages and {symbols} symbol notes to {dir}",
);
pub const READER_MAXIMIZE: UiMessage = UiMessage::new(
    "views.wiki_view.reader_maximize",
    "最大化阅读区",
    "Maximize reader",
);
pub const READER_RESTORE: UiMessage = UiMessage::new(
    "views.wiki_view.reader_restore",
    "还原阅读区（Esc）",
    "Restore reader (Esc)",
);
pub const READER_MAXIMIZED_BANNER: UiMessage = UiMessage::new(
    "views.wiki_view.reader_maximized_banner",
    "聚焦阅读模式",
    "Focus reading mode",
);
pub const MORE_ACTIONS: UiMessage = UiMessage::new(
    "views.wiki_view.more_actions",
    "更多操作",
    "More actions",
);
pub const PAGER_PREV: UiMessage = UiMessage::new(
    "views.wiki_view.pager_prev",
    "上一页",
    "Previous",
);
pub const PAGER_NEXT: UiMessage = UiMessage::new(
    "views.wiki_view.pager_next",
    "下一页",
    "Next",
);
pub const TRACE_TOGGLE_SHOW: UiMessage = UiMessage::new(
    "views.wiki_view.trace_toggle_show",
    "展开查证轨迹 ({count})",
    "Show trace ({count})",
);
pub const TRACE_TOGGLE_HIDE: UiMessage = UiMessage::new(
    "views.wiki_view.trace_toggle_hide",
    "收起查证轨迹",
    "Hide trace",
);
pub const STAGE_ACTION_READ: UiMessage = UiMessage::new(
    "views.wiki_view.stage_action_read",
    "读取",
    "READ",
);
pub const STAGE_ACTION_GREP: UiMessage = UiMessage::new(
    "views.wiki_view.stage_action_grep",
    "检索",
    "GREP",
);
pub const STAGE_ACTION_SYMBOL: UiMessage = UiMessage::new(
    "views.wiki_view.stage_action_symbol",
    "符号",
    "SYM",
);
pub const STAGE_ACTION_TREE: UiMessage = UiMessage::new(
    "views.wiki_view.stage_action_tree",
    "结构",
    "TREE",
);
pub const STAGE_ACTION_TOOL: UiMessage = UiMessage::new(
    "views.wiki_view.stage_action_tool",
    "查证",
    "TOOL",
);
pub const BREADCRUMB_ROOT: UiMessage = UiMessage::new(
    "views.wiki_view.breadcrumb_root",
    "知识目录",
    "Knowledge",
);
pub const SEARCH_SHORTCUT_HINT: UiMessage = UiMessage::new(
    "views.wiki_view.search_shortcut_hint",
    "支持全局快捷检索（Ctrl+P）",
    "Quick search available via Ctrl+P",
);
pub const SOURCES_COUNT_BADGE: UiMessage = UiMessage::new(
    "views.wiki_view.sources_count_badge",
    "{count} 处引用",
    "{count} sources",
);

#[cfg(test)]
const ALL_MESSAGES: &[UiMessage] = &[
    TITLE,
    RECHECK_INDEX,
    OPEN_REPO_FIRST,
    SEARCH_PLACEHOLDER,
    NARROW_TAB_NAV,
    NARROW_TAB_DOC,
    FILTER_ALL,
    LOADING_INDEX_AND_CLUSTER,
    LOADING_SYMBOL_LENS,
    QUEUED_FOR_WIKI_POOL,
    PLAN_RUNNING,
    APPLY_RUNNING,
    SAVE_RUNNING,
    OVERVIEW_RUNNING,
    PAGE_RUNNING,
    SYMBOL_RUNNING,
    FILE_RUNNING,
    JOB_ELAPSED,
    JOB_WAITING,
    JOB_THINKING,
    JOB_RECEIVING,
    JOB_RECEIVING_PLAN,
    JOB_STAGE_QUEUED,
    JOB_STAGE_WORKING,
    JOB_STAGE_WAITING,
    JOB_STAGE_THINKING,
    JOB_STAGE_RECEIVING,
    JOB_STAGE_CANCELLING,
    JOB_OPEN_TARGET,
    TOOL_QUERY,
    RECENT_ACTIVITY_TITLE,
    LEFT_TREE_UNPLANNED_TITLE,
    LEFT_TREE_UNPLANNED_DESC,
    LEFT_TREE_FILTER_EMPTY,
    LEFT_TREE_CLEAR_FILTER,
    PENDING_CANDIDATE_FILES,
    PENDING_EMPTY_ACTION_HINT,
    FINALIZING,
    WAITING_FOR_BODY,
    SHOWING_PREVIOUS,
    STREAMING_TAIL_NOTE,
    CANCELLING_JOB,
    ONBOARDING_BADGE,
    ONBOARDING_TITLE,
    ONBOARDING_DESC,
    ONBOARDING_WITH_NOTES,
    ONBOARDING_CTA,
    AI_NOT_CONFIGURED_HINT,
    OPEN_AI_SETTINGS,
    GENERATE_ALL,
    UPDATE_STALE,
    REPLAN_OUTLINE,
    CLEAR_WIKI,
    CANCEL_QUEUE,
    GENERATE_PAGE,
    INCREMENTAL_UPDATE,
    FULL_REWRITE,
    COPY_MARKDOWN,
    COPIED_MARKDOWN,
    RETRY_PAGE,
    STATUS_PENDING,
    STATUS_GENERATING,
    STATUS_READY,
    STATUS_FAILED,
    STALE_DIRECT,
    STALE_INDIRECT,
    STALE_TOUCHED,
    STALE_BASE_UNAVAILABLE,
    BRANCH_MISMATCH_BANNER,
    SYNC_TO_CURRENT_BRANCH,
    BRANCH_MISMATCH_GUARD_ERROR,
    OUTLINE_DRIFT_BANNER,
    LANGUAGE_MISMATCH_BANNER,
    WORKTREE_DIRTY_NOTE,
    GIT_OP_PAUSED_BANNER,
    STALE_DIRECT_DETAIL,
    STALE_INDIRECT_DETAIL,
    STALE_BASE_LOST_DETAIL,
    STREAMING_PREVIEW_NOTE,
    KIND_OVERVIEW,
    KIND_MODULE,
    DEPS_SECTION_TITLE,
    DEPS_INBOUND,
    DEPS_OUTBOUND,
    VERIFIED_SOURCES_TITLE,
    TOC_TITLE,
    KEY_SYMBOLS_TITLE,
    PENDING_SKELETON_HINT,
    SYMBOL_OPEN_SOURCE,
    SYMBOL_AI_DEEP_DIVE,
    SYMBOL_AI_REFRESH,
    SYMBOL_ZERO_TOKEN_BADGE,
    SYMBOL_AI_CARD_TITLE,
    SYMBOL_AI_PROMPT_HINT,
    SYMBOL_CALL_GRAPH_TITLE,
    SYMBOL_CALLERS,
    SYMBOL_CALLEES,
    SYMBOL_NO_CALLERS,
    SYMBOL_NO_CALLEES,
    SYMBOL_MEMBERS_TITLE,
    SYMBOL_MODULE_EXCERPT,
    SYMBOL_READ_FULL_MODULE,
    SYMBOL_NAV_BACK,
    SYMBOL_TREE_EMPTY,
    OMNI_GROUP_FILES,
    OMNI_SEARCHING,
    OMNI_NO_RESULTS,
    DIALOG_BATCH_TITLE,
    DIALOG_BATCH_DESC,
    DIALOG_BATCH_CONFIRM,
    DIALOG_CLEAR_TITLE,
    DIALOG_CLEAR_DESC,
    DIALOG_CLEAR_CONFIRM,
    DIALOG_CANCEL,
    CLUSTER_FILE_SYM_FULL,
    FILE_SYMBOL_COUNT,
    BATCH_PAUSED_FAILURES,
    WIKI_CLEARED_TOAST,
    QUEUE_PROGRESS_TEXT,
    FIND_IN_PAGE_PLACEHOLDER,
    FIND_IN_PAGE_TOOLTIP,
    FIND_MATCH_COUNTER,
    FIND_NO_MATCHES,
    FIND_CASE_SENSITIVE,
    FIND_PREV_MATCH,
    FIND_NEXT_MATCH,
    FIND_CLOSE,
    CODE_COPIED,
    EXPORT_MARKDOWN,
    EXPORT_FOLDER_TITLE,
    EXPORT_SUCCESS_TOAST,
    READER_MAXIMIZE,
    READER_RESTORE,
    READER_MAXIMIZED_BANNER,
    MORE_ACTIONS,
    PAGER_PREV,
    PAGER_NEXT,
    TRACE_TOGGLE_SHOW,
    TRACE_TOGGLE_HIDE,
    STAGE_ACTION_READ,
    STAGE_ACTION_GREP,
    STAGE_ACTION_SYMBOL,
    STAGE_ACTION_TREE,
    STAGE_ACTION_TOOL,
    BREADCRUMB_ROOT,
    SEARCH_SHORTCUT_HINT,
    SOURCES_COUNT_BADGE,
];

#[cfg(test)]
#[path = "../tests/view_resources.rs"]
mod tests;

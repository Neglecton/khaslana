//! 面向固定 Commit 的共享只读代码与快照索引工具集（Code Wiki 与 AI 评审共用）。
//!
//! 默认包含严格绑定目标 `commit_oid` 的 7 个只读工具。Wiki 注入授权策略后使用受控查询：
//! `read_lines`、`get_file_tree`、`search_code`、
//! `search_symbols`、`get_symbol_detail`、`trace_path`、`check_index_coverage`。
//! 明确排除依赖工作区/比较模式的 `get_blame`、`get_file_history`、`read_diff`。
//!
//! 所有参数化约束（单结果字符上限、是否启用敏感文件拒读）由调用方配置。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::GitService;
use crate::ai::client::ToolSchema;
use crate::ai::prompt::text as localized;
use crate::code_index::{self, DetailOutcome, SearchOptions, TraceDirection, TraceOutcome};
use crate::language::Language;
use crate::types::{DiffEncodingChoice, GitError, Result};
use crate::wiki::is_sensitive_path;

const READ_LINES_MAX_LINES: usize = 800;
const READ_LINES_MAX_BYTES: u64 = 1024 * 1024;
const FILE_TREE_MAX_ENTRIES: usize = 500;
const SEARCH_MAX_HITS: usize = 100;
const SYMBOL_DETAIL_MAX_SOURCE_LINES: usize = 400;
const SYMBOL_DETAIL_MAX_CALLERS: usize = 20;
const SYMBOL_DETAIL_MAX_CALLEES: usize = 40;

/// Commit 只读工具集配置。
#[derive(Clone, Copy, Debug)]
pub struct CommitToolsConfig {
    /// 单次工具返回的最大字符预算。
    pub max_result_chars: usize,
    /// 是否强制拒绝读取 `.env*` / `*.pem` / `id_rsa` 等敏感文件。
    pub block_sensitive_paths: bool,
}

/// 面向固定 Commit 的只读代码 + 快照索引工具执行器。
pub struct CommitReadOnlyTools {
    root: PathBuf,
    commit: String,
    db_path: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    config: CommitToolsConfig,
    index_disabled: bool,
    snapshot_guard: Option<code_index::CommitSnapshotGuard>,
    wiki_generation: Option<String>,
    wiki_policy: Option<crate::wiki::access::WikiAccessPolicy>,
    wiki_language: Language,
    planning: Option<crate::wiki::access::Planning>,
}

#[derive(Deserialize)]
struct ReadLinesArgs {
    path: String,
    start: Option<usize>,
    end: Option<usize>,
}

#[derive(Deserialize)]
struct FileTreeArgs {
    path: Option<String>,
}

#[derive(Deserialize)]
struct SearchCodeArgs {
    query: String,
    is_regex: Option<bool>,
    path_prefix: Option<String>,
}

impl CommitReadOnlyTools {
    pub fn new(
        root: PathBuf,
        commit: String,
        snapshot_db: Option<PathBuf>,
        data_dir: Option<PathBuf>,
        config: CommitToolsConfig,
    ) -> Self {
        Self {
            root,
            commit,
            db_path: snapshot_db,
            data_dir,
            config,
            index_disabled: false,
            snapshot_guard: None,
            wiki_generation: None,
            wiki_policy: None,
            wiki_language: Language::default(),
            planning: None,
        }
    }

    pub(crate) fn set_wiki_result_limit(&mut self, limit: usize) {
        self.config.max_result_chars = limit;
    }

    pub fn set_wiki_policy(&mut self, policy: crate::wiki::access::WikiAccessPolicy) {
        self.wiki_policy = Some(policy);
        if self.planning.is_some() {
            self.planning = Some(Default::default());
        }
        self.wiki_generation = None;
        self.snapshot_guard = None;
        self.index_disabled |= self.db_path.is_none();
    }

    /// 规划沿用 Wiki 的授权和语言，返回与实际分发白名单一致的专用声明。
    pub(crate) fn configure_planning(&mut self) -> Vec<ToolSchema> {
        self.planning.get_or_insert_with(Default::default);
        self.index_disabled |= self.db_path.is_none();
        crate::wiki::access::Planning::schemas(self.wiki_language, !self.index_disabled)
    }

    /// Wiki 已在任务开始时决定是否降级。未提供快照时，即使模型自行构造索引调用也不能重新建库。
    pub(crate) fn configure_wiki_tools(&mut self, language: Language) -> Vec<ToolSchema> {
        self.wiki_language = language;
        if self.planning.is_some() { return self.configure_planning(); }
        self.index_disabled |= self.db_path.is_none();
        let mut tools = Self::tool_schemas(language);
        if self.index_disabled {
            tools.retain(|tool| matches!(tool.name, "read_lines" | "get_file_tree" | "search_code"));
        }
        if self.wiki_policy.is_some() {
            crate::wiki::access::schemas(&mut tools, language);
        }
        tools
    }

    /// 构造 7 个固定 Commit 只读工具的通用 Schema（不含评审专用措辞）。
    pub fn tool_schemas(language: Language) -> Vec<ToolSchema> {
        vec![
            ToolSchema {
                name: "read_lines",
                description: localized(
                    language,
                    "读取目标提交上某文件的指定行范围（1 基闭区间，最多 800 行），返回带行号的文本。",
                    "Read an inclusive 1-based line range (max 800 lines) of a file at the target commit, with line numbers.",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": localized(language, "仓库相对路径", "Repository-relative path") },
                        "start": { "type": "integer", "description": localized(language, "起始行（默认 1）", "Start line (default 1)") },
                        "end": { "type": "integer", "description": localized(language, "结束行（默认起始行 + 800）", "End line (default start + 800)") }
                    },
                    "required": ["path"]
                }),
            },
            ToolSchema {
                name: "get_file_tree",
                description: localized(
                    language,
                    "列出目标提交某目录的直接子条目（不传 path 为仓库根）。",
                    "List direct children of a directory at the target commit (omit path for root).",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": localized(language, "目录路径（默认根目录）", "Directory path (default root)") }
                    }
                }),
            },
            ToolSchema {
                name: "search_code",
                description: localized(
                    language,
                    "在目标提交的代码中按子串或正则逐行搜索，返回文件、行号与命中行；可用目录前缀缩小范围。",
                    "Search code at the target commit by substring or regex, returning paths, line numbers and matching lines. Narrow scope with a directory prefix.",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": localized(language, "搜索内容（子串或正则）", "Search query (substring or regex)") },
                        "is_regex": { "type": "boolean", "description": localized(language, "是否按正则解释（默认 false）", "Interpret as regex (default false)") },
                        "path_prefix": { "type": "string", "description": localized(language, "可选目录前缀（如 src/）", "Optional directory prefix (e.g. src/)") }
                    },
                    "required": ["query"]
                }),
            },
            ToolSchema {
                name: "search_symbols",
                description: localized(
                    language,
                    "在目标提交的代码快照索引中检索定义、签名和文档。返回 qualified_name 和位置，供 get_symbol_detail / trace_path 使用。",
                    "Search symbol definitions, signatures and docs in the target commit snapshot index. Returns qualified_name and locations for get_symbol_detail / trace_path.",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "query": { "type": "string" },
                        "label": { "type": "string" },
                        "file_pattern": { "type": "string" },
                        "name_pattern": { "type": "string" },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "offset": { "type": "integer", "minimum": 0 }
                    },
                    "required": ["query"]
                }),
            },
            ToolSchema {
                name: "get_symbol_detail",
                description: localized(
                    language,
                    "读取目标提交中某符号的定义位置、签名、文档、1 跳上下游调用与源码（最多 400 行）。name 优先传 search_symbols 返回的 qualified_name。",
                    "Read definition location, signature, docs, 1-hop callers/callees and source (max 400 lines) of a symbol at the target commit. Prefer qualified_name from search_symbols.",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }),
            },
            ToolSchema {
                name: "trace_path",
                description: localized(
                    language,
                    "在目标提交的代码快照索引中沿调用边追踪。function_name 优先使用 qualified_name；direction=inbound/outbound/both，depth 默认 2 最大 8。",
                    "Trace call edges in the target commit snapshot index. Prefer qualified_name for function_name; direction=inbound/outbound/both, depth default 2 max 8.",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "function_name": { "type": "string" },
                        "direction": { "type": "string", "enum": ["inbound", "outbound", "both"] },
                        "depth": { "type": "integer", "minimum": 1, "maximum": 8 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 },
                        "offset": { "type": "integer", "minimum": 0 }
                    },
                    "required": ["function_name"]
                }),
            },
            ToolSchema {
                name: "check_index_coverage",
                description: localized(
                    language,
                    "核对目标提交的索引覆盖范围，报告语法错误、跳过文件与未解析调用数；部分覆盖需使用 read_lines / search_code 回读源码。",
                    "Check snapshot index coverage at the target commit, reporting syntax errors, skipped files and unresolved calls.",
                ),
                parameters: json!({
                    "type": "object",
                    "properties": {
                        "paths": { "type": "array", "items": { "type": "string" } },
                        "scopes": { "type": "array", "items": { "type": "string" } },
                        "offset": { "type": "integer", "minimum": 0 },
                        "limit": { "type": "integer", "minimum": 1, "maximum": 100 }
                    },
                    "anyOf": [{ "required": ["paths"] }, { "required": ["scopes"] }]
                }),
            },
        ]
    }

    /// 工具调用参数一行摘要（供时间线或状态条展示）。
    pub fn args_summary(name: &str, arguments: &str, output_language: Language) -> String {
        let value: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
        let quote = |text: &str| {
            let mut visible = text.replace('\n', " ");
            if visible.chars().count() > 60 {
                visible = visible.chars().take(60).collect::<String>() + "…";
            }
            visible
        };
        match name {
            "read_lines" => {
                let path = value["path"].as_str().unwrap_or("");
                match (value["start"].as_u64(), value["end"].as_u64()) {
                    (Some(s), Some(e)) => format!("read_lines {path}:{s}-{e}"),
                    (Some(s), None) => format!("read_lines {path}:{s}-…"),
                    _ => format!("read_lines {path}"),
                }
            }
            "get_file_tree" => {
                let path = value["path"].as_str().unwrap_or("");
                if path.is_empty() {
                    "get_file_tree /".to_string()
                } else {
                    format!("get_file_tree {path}")
                }
            }
            "search_code" => format!(
                "search_code {}{}",
                quote(value["query"].as_str().unwrap_or("")),
                if value["is_regex"].as_bool().unwrap_or(false) {
                    localized(output_language, "（正则）", " (regex)")
                } else {
                    ""
                }
            ),
            "search_symbols" => format!("search_symbols {}", quote(value["query"].as_str().unwrap_or(""))),
            "get_symbol_detail" => format!("get_symbol_detail {}", quote(value["name"].as_str().unwrap_or(""))),
            "trace_path" => format!("trace_path {}", quote(value["function_name"].as_str().unwrap_or(""))),
            "check_index_coverage" => "check_index_coverage".to_string(),
            other => other.to_string(),
        }
    }

    /// 按工具名分发执行；自动应用敏感文件拒读与结果字符预算截断。
    pub fn dispatch_in(
        &mut self,
        service: &GitService,
        repo: &git2::Repository,
        name: &str,
        arguments: &str,
        cancelled: &AtomicBool,
        language: Language,
    ) -> Result<String> {
        if self.planning.is_some() && self.wiki_policy.is_none() {
            return Err(GitError::Message("denied".into()));
        }
        if let Some(policy) = self.wiki_policy.clone() {
            policy.check()?;
            if cancelled.load(Ordering::Acquire) || !GitService::open_repository(&self.root)
                .is_ok_and(|bound| bound.path() == repo.path())
            {
                return Err(GitError::Message("cancelled_or_repository_changed".into()));
            }
            if self.planning.is_some() {
                if policy.roots().is_some_and(|roots| roots.is_empty()) {
                    return Err(GitError::Message("denied".into()));
                }
                let args = crate::wiki::access::Planning::parse(name, arguments)?;
                let db = match name {
                    "search_symbols" | "get_symbol_detail" | "trace_path" => {
                        // 首次快照校验会比对整个提交。缺失或失效后本次规划只允许继续查 Git。
                        let path = self.ensure_snapshot(cancelled, language).map_err(|_| {
                            self.index_disabled = true;
                            GitError::Message("snapshot_unavailable".into())
                        })?;
                        Some(path)
                    }
                    "read_lines" | "get_file_tree" | "search_files" | "search_text" => None,
                    _ => return Err(GitError::Message("unknown_tool".into())),
                };
                let snapshot = db.as_deref().zip(self.wiki_generation.as_deref());
                return self.planning.as_mut().unwrap().dispatch(
                    repo, &self.commit, policy, cancelled, snapshot, name, args, self.config.max_result_chars,
                );
            }
            let db = match name {
                "search_symbols" | "get_symbol_detail" | "trace_path" | "check_index_coverage" => {
                    Some(self.ensure_snapshot(cancelled, language)?)
                }
                "find_references" if !self.index_disabled => self.ensure_snapshot(cancelled, language).ok(),
                _ => None,
            };
            let response = crate::wiki::access::dispatch(
                repo, &self.commit, &policy, cancelled, db.as_deref(), name, arguments, self.config.max_result_chars,
            )?;
            policy.check()?;
            if let Some(path) = db && code_index::index_generation(&path)? != self.wiki_generation {
                return Err(GitError::Message("snapshot_changed".into()));
            }
            return Ok(response);
        }
        let parse_err = |err: serde_json::Error| {
            GitError::Message(match language {
                Language::ZhCn => format!("参数解析失败：{err}"),
                Language::En => format!("Failed to parse arguments: {err}"),
            })
        };
        match name {
            "read_lines" => {
                let args: ReadLinesArgs = serde_json::from_str(arguments).map_err(parse_err)?;
                self.tool_read_lines(service, repo, &args, language)
            }
            "get_file_tree" => {
                let args: FileTreeArgs = serde_json::from_str(arguments).map_err(parse_err)?;
                self.tool_get_file_tree(service, repo, args.path.as_deref(), language)
            }
            "search_code" => {
                let args: SearchCodeArgs = serde_json::from_str(arguments).map_err(parse_err)?;
                self.tool_search_code(
                    service,
                    repo,
                    &args.query,
                    args.is_regex.unwrap_or(false),
                    args.path_prefix
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty()),
                    language,
                )
            }
            "search_symbols" | "get_symbol_detail" | "trace_path" | "check_index_coverage" => {
                self.dispatch_index_tool(service, repo, name, arguments, cancelled, language)
            }
            other => Err(GitError::Message(match language {
                Language::ZhCn => format!("未知工具：{other}"),
                Language::En => format!("Unknown tool: {other}"),
            })),
        }
    }

    fn ensure_snapshot(&mut self, cancelled: &AtomicBool, language: Language) -> Result<PathBuf> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(GitError::Message(
                localized(language, "任务已取消", "Task cancelled").into(),
            ));
        }
        if self.index_disabled {
            return Err(GitError::Message(localized(
                language,
                "快照索引不可用，请使用 read_lines、get_file_tree 或 search_code。",
                "Snapshot index unavailable. Use read_lines, get_file_tree or search_code.",
            ).into()));
        }
        if let Some(policy) = &self.wiki_policy {
            // Wiki 的进入确认已决定快照身份，缺失或过期时禁止由工具隐式创建索引。
            policy.check()?;
            // 快照的结构与提交树只在首次查询时匹配，后续查询在同一使用锁下核对代际。
            if let (Some(_), Some(path), Some(version)) = (&self.snapshot_guard, &self.db_path, &self.wiki_generation) {
                if code_index::index_generation(path)?.as_ref() != Some(version) {
                    return Err(GitError::Message("snapshot_changed".into()));
                }
                return Ok(path.clone());
            }
            let (path, guard) = self.data_dir.clone().or_else(crate::storage::active_data_dir)
                .and_then(|data| code_index::existing_commit_snapshot(&data, &self.root, &self.commit))
                .filter(|(path, _)| Some(path) == self.db_path.as_ref())
                .ok_or_else(|| GitError::Message("snapshot_unavailable".into()))?;
            let version = code_index::index_generation(&path)?.ok_or_else(|| GitError::Message("snapshot_unavailable".into()))?;
            self.wiki_generation = Some(version);
            self.snapshot_guard = Some(guard);
            return Ok(path);
        }
        let path = match &self.db_path {
            Some(p) => p.clone(),
            None => {
                let data = self
                    .data_dir
                    .clone()
                    .or_else(crate::storage::active_data_dir)
                    .ok_or_else(|| {
                        GitError::Message(
                            localized(
                                language,
                                "数据目录不可用，无法建立提交快照索引",
                                "Data directory unavailable; cannot build commit snapshot index",
                            )
                            .into(),
                        )
                    })?;
                let p = code_index::commit_index_path(&data, &self.root, &self.commit)?;
                self.db_path = Some(p.clone());
                p
            }
        };
        // 首次建库前取得共享守卫，直至本轮工具执行器销毁；同一提交后续查询不重复扫描快照。
        if self.snapshot_guard.is_some() {
            return Ok(path);
        }
        let guard = code_index::guard_commit_snapshot(&path)?;
        match code_index::ensure_commit_index(&self.root, &self.commit, &path, cancelled) {
            Ok(true) => {}
            Ok(false) => return Err(GitError::Message(
                localized(language, "任务已取消", "Task cancelled").into(),
            )),
            Err(err) => {
                // 固定提交的文件数不会变化。只记住超限，锁竞争等临时失败允许继续重试。
                self.index_disabled = err.is_message(
                    crate::types::domain_ui_resources::THE_REVIEW_INDEX_EXCEEDS_THE_LIMIT_OF_FILES.key,
                );
                return Err(err);
            }
        }
        self.snapshot_guard = Some(guard);
        Ok(path)
    }

    fn tool_read_lines(
        &self,
        service: &GitService,
        repo: &git2::Repository,
        args: &ReadLinesArgs,
        language: Language,
    ) -> Result<String> {
        let rel = args.path.trim().replace('\\', "/");
        if rel.is_empty() {
            return Err(GitError::Message(
                localized(language, "缺少 path 参数", "Missing path argument").into(),
            ));
        }
        if self.config.block_sensitive_paths && is_sensitive_path(&rel) {
            return Err(GitError::Message(match language {
                Language::ZhCn => format!("已拒绝读取敏感路径：{rel}"),
                Language::En => format!("Blocked reading sensitive path: {rel}"),
            }));
        }
        let path = PathBuf::from(&rel);
        let commit = service.find_commit_by_oid(repo, &self.commit)?;
        let tree = commit.tree()?;
        let entry = tree.get_path(&path).map_err(|_| {
            GitError::Message(match language {
                Language::ZhCn => format!("文件不存在：{rel}"),
                Language::En => format!("File does not exist: {rel}"),
            })
        })?;
        if let Ok(odb) = repo.odb()
            && let Ok((size, _)) = odb.read_header(entry.id())
            && size as u64 > READ_LINES_MAX_BYTES
        {
            return Ok(match language {
                Language::ZhCn => format!("（{rel} 超过 1MB，超出读取上限，请缩小范围）"),
                Language::En => format!("({rel} exceeds the 1MB read limit; narrow scope)"),
            });
        }

        let content =
            service.browse_file_content(repo, &self.commit, &path, DiffEncodingChoice::Auto)?;
        if content.is_binary {
            return Ok(match language {
                Language::ZhCn => format!("（{rel} 是二进制文件，无法按行读取）"),
                Language::En => format!("({rel} is binary and cannot be read by line)"),
            });
        }
        let (start, end) = clamp_range(content.lines.len(), args.start, args.end);
        let mut text = String::new();
        for (idx, line) in content
            .lines
            .iter()
            .enumerate()
            .take(end)
            .skip(start.saturating_sub(1))
        {
            text.push_str(&format!("{:>5} | {}\n", idx + 1, line));
        }
        if text.is_empty() {
            text.push_str(localized(language, "（文件为空）\n", "(Empty file)\n"));
        }
        Ok(truncate_chars(&text, self.config.max_result_chars, language))
    }

    fn tool_get_file_tree(
        &self,
        service: &GitService,
        repo: &git2::Repository,
        path: Option<&str>,
        language: Language,
    ) -> Result<String> {
        let prefix = path
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(PathBuf::from);
        let mut entries = service.browse_tree_entries(repo, &self.commit, prefix.as_deref())?;
        if self.config.block_sensitive_paths {
            entries.retain(|entry| !is_sensitive_path(&entry.path));
        }
        let mut text = String::new();
        for entry in entries.iter().take(FILE_TREE_MAX_ENTRIES) {
            match entry.kind {
                crate::types::BrowseEntryKind::Directory => {
                    text.push_str(&format!("dir  {}/\n", entry.name));
                }
                crate::types::BrowseEntryKind::Submodule => {
                    text.push_str(&match language {
                        Language::ZhCn => format!("sub  {} (子模块)\n", entry.name),
                        Language::En => format!("sub  {} (submodule)\n", entry.name),
                    });
                }
                crate::types::BrowseEntryKind::File => {
                    text.push_str(&format!("file {} ({} B)\n", entry.name, entry.size));
                }
            }
        }
        if entries.len() > FILE_TREE_MAX_ENTRIES {
            text.push_str(&match language {
                Language::ZhCn => {
                    format!("…（共 {} 条，仅显示前 {FILE_TREE_MAX_ENTRIES} 条）\n", entries.len())
                }
                Language::En => format!(
                    "… ({} entries total; showing first {FILE_TREE_MAX_ENTRIES})\n",
                    entries.len()
                ),
            });
        }
        Ok(truncate_chars(&text, self.config.max_result_chars, language))
    }

    fn tool_search_code(
        &self,
        service: &GitService,
        repo: &git2::Repository,
        query: &str,
        is_regex: bool,
        path_prefix: Option<&str>,
        language: Language,
    ) -> Result<String> {
        let matches = service.search_code(
            repo,
            &self.commit,
            query,
            is_regex,
            path_prefix,
            SEARCH_MAX_HITS,
        )?;
        let mut text = String::new();
        for hit in matches {
            if self.config.block_sensitive_paths && is_sensitive_path(&hit.path) {
                continue;
            }
            text.push_str(&format!("{}:{}: {}\n", hit.path, hit.lineno, hit.line));
        }
        if text.is_empty() {
            text.push_str(localized(language, "（没有命中）\n", "(No matches)\n"));
        }
        Ok(truncate_chars(&text, self.config.max_result_chars, language))
    }

    fn dispatch_index_tool(
        &mut self,
        service: &GitService,
        repo: &git2::Repository,
        name: &str,
        arguments: &str,
        cancelled: &AtomicBool,
        language: Language,
    ) -> Result<String> {
        let args: Value = serde_json::from_str(arguments).map_err(|err| {
            GitError::Message(match language {
                Language::ZhCn => format!("参数解析失败：{err}"),
                Language::En => format!("Failed to parse arguments: {err}"),
            })
        })?;
        let db = self.ensure_snapshot(cancelled, language)?;
        let offset = args["offset"].as_u64().unwrap_or(0) as usize;
        let limit = (args["limit"].as_u64().unwrap_or(30) as usize).clamp(1, 100);
        let required = |key: &str| {
            args[key]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| {
                    GitError::Message(match language {
                        Language::ZhCn => format!("缺少参数 {key}"),
                        Language::En => format!("Missing argument {key}"),
                    })
                })
        };

        let mut value = match name {
            "search_symbols" => {
                let mut options = SearchOptions {
                    query: Some(required("query")?),
                    label: args["label"].as_str(),
                    file_pattern: args["file_pattern"].as_str(),
                    name_pattern: args["name_pattern"].as_str(),
                    qn_pattern: None,
                    offset,
                    limit,
                };
                if self.config.block_sensitive_paths {
                    // 不能用原始总数泄露敏感文件中的命中，也不能让它们占掉可见结果的页码。
                    // 分批读取，确认还有下一页即可停下；未读到末尾时不声称知道总数。
                    options.offset = 0;
                    options.limit = 128;
                    let mut hits = Vec::new();
                    let mut visible = 0usize;
                    let total = loop {
                        let (batch, raw_total) = code_index::search_symbols_with_options(&db, &options)?;
                        options.offset += batch.len();
                        let exhausted = batch.is_empty() || options.offset >= raw_total;
                        for hit in batch.into_iter().filter(|h| !is_sensitive_path(&h.file_path)) {
                            if visible >= offset && hits.len() < limit {
                                hits.push(hit);
                            }
                            visible += 1;
                        }
                        if exhausted || visible > offset.saturating_add(limit) || offset >= raw_total {
                            break exhausted.then_some(visible);
                        }
                        if cancelled.load(Ordering::Relaxed) {
                            return Err(GitError::Message(localized(language, "任务已取消", "Task cancelled").into()));
                        }
                    };
                    json!({ "results": hits, "total": total, "offset": offset,
                        "has_more": visible > offset.saturating_add(limit) })
                } else {
                    let (hits, total) = code_index::search_symbols_with_options(&db, &options)?;
                    json!({ "results": hits, "total": total, "offset": offset })
                }
            }
            "get_symbol_detail" => match code_index::symbol_detail(&db, None, required("name")?)? {
                DetailOutcome::Found(mut detail) => {
                    if self.config.block_sensitive_paths && is_sensitive_path(&detail.file_path) {
                        return Err(blocked_symbol(language));
                    }
                    // 保留 1 跳上下游调用减少额外 trace_path 轮次；开启敏感路径守卫时必须按边与调用点双过滤。
                    if self.config.block_sensitive_paths {
                        detail.callers.retain(visible_trace_hop);
                        detail.callees.retain(visible_trace_hop);
                    }
                    let callers_total = detail.callers.len();
                    let callees_total = detail.callees.len();
                    let callers_truncated = callers_total > SYMBOL_DETAIL_MAX_CALLERS;
                    let callees_truncated = callees_total > SYMBOL_DETAIL_MAX_CALLEES;
                    detail.callers.truncate(SYMBOL_DETAIL_MAX_CALLERS);
                    detail.callees.truncate(SYMBOL_DETAIL_MAX_CALLEES);

                    let mut val = serde_json::to_value(&*detail)
                        .map_err(|e| GitError::Message(e.to_string()))?;
                    val["callers_total"] = json!(callers_total);
                    val["callees_total"] = json!(callees_total);
                    if callers_truncated || callees_truncated {
                        val["has_more"] = json!(true);
                    }
                    let tree = service.find_commit_by_oid(repo, &self.commit)?.tree()?;
                    let rel_path = Path::new(&detail.file_path);
                    let entry = tree.get_path(rel_path)?;
                    let oversized = repo
                        .odb()
                        .ok()
                        .and_then(|odb| odb.read_header(entry.id()).ok())
                        .is_some_and(|(size, _)| size as u64 > READ_LINES_MAX_BYTES);
                    let (source, truncated) = if oversized {
                        (Vec::new(), true)
                    } else if let Ok(content) = service.browse_file_content(
                        repo,
                        &self.commit,
                        rel_path,
                        DiffEncodingChoice::Auto,
                    ) && !content.is_binary
                    {
                        let span = detail.end_line.saturating_sub(detail.start_line) as usize + 1;
                        let lines: Vec<String> = content
                            .lines
                            .into_iter()
                            .skip(detail.start_line.saturating_sub(1) as usize)
                            .take(span.min(SYMBOL_DETAIL_MAX_SOURCE_LINES))
                            .collect();
                        (lines, span > SYMBOL_DETAIL_MAX_SOURCE_LINES)
                    } else {
                        (Vec::new(), false)
                    };
                    val["source"] = json!({
                        "start_line": detail.start_line,
                        "lines": source,
                        "truncated": truncated
                    });
                    val["source_freshness"] = json!("commit_snapshot");
                    val
                }
                DetailOutcome::Ambiguous(mut candidates) => {
                    if self.config.block_sensitive_paths {
                        candidates.retain(|c| !is_sensitive_path(&c.file_path));
                    }
                    json!({ "status": "ambiguous", "suggestions": candidates })
                }
                DetailOutcome::NotFound => json!({
                    "status": "not_found",
                    "hint": localized(language, "先用 search_symbols 取得目标提交中的 qualified_name", "Use search_symbols first to obtain qualified_name at the target commit")
                }),
            },
            "trace_path" => match code_index::trace_calls_page(
                &db,
                required("function_name")?,
                TraceDirection::parse(args["direction"].as_str().unwrap_or("both")),
                (args["depth"].as_u64().unwrap_or(2) as u32).clamp(1, 8),
                // 底层已完整遍历可达节点。受保护查询在剔除敏感边之后再分方向统计、分页。
                if self.config.block_sensitive_paths { usize::MAX } else { limit },
                if self.config.block_sensitive_paths { 0 } else { offset },
            )? {
                TraceOutcome::Found(mut result) => {
                    if self.config.block_sensitive_paths {
                        // TraceResult 本身没有根路径。按实际解析出的限定名核对，不能只检查两侧邻居。
                        let candidates = code_index::find_symbol_candidates(&db, &result.qualified_name)?;
                        if !candidates.iter().any(|c| {
                            c.qualified_name == result.qualified_name && !is_sensitive_path(&c.file_path)
                        }) {
                            return Err(blocked_symbol(language));
                        }
                        result.callers.retain(visible_trace_hop);
                        result.callees.retain(visible_trace_hop);
                        result.callers_total = result.callers.len();
                        result.callees_total = result.callees.len();
                        result.offset = offset;
                        result.has_more = offset.saturating_add(limit) < result.callers_total.max(result.callees_total);
                        result.callers = result.callers.into_iter().skip(offset).take(limit).collect();
                        result.callees = result.callees.into_iter().skip(offset).take(limit).collect();
                    }
                    serde_json::to_value(result).map_err(|e| GitError::Message(e.to_string()))?
                }
                TraceOutcome::Ambiguous(mut candidates) => {
                    if self.config.block_sensitive_paths {
                        candidates.retain(|c| !is_sensitive_path(&c.file_path));
                    }
                    json!({ "status": "ambiguous", "suggestions": candidates })
                }
                TraceOutcome::NotFound => json!({
                    "status": "not_found",
                    "hint": localized(language, "先用 search_symbols 确认限定名", "Verify qualified_name with search_symbols first")
                }),
            },
            "check_index_coverage" => {
                let strings = |key: &str| -> Result<Vec<String>> {
                    match args.get(key) {
                        None => Ok(Vec::new()),
                        Some(v) => v
                            .as_array()
                            .ok_or_else(|| {
                                GitError::Message(match language {
                                    Language::ZhCn => format!("{key} 必须是字符串数组"),
                                    Language::En => format!("{key} must be an array of strings"),
                                })
                            })?
                            .iter()
                            .map(|item| {
                                item.as_str().map(str::to_string).ok_or_else(|| {
                                    GitError::Message(match language {
                                        Language::ZhCn => format!("{key} 必须是字符串数组"),
                                        Language::En => {
                                            format!("{key} must be an array of strings")
                                        }
                                    })
                                })
                            })
                            .collect(),
                    }
                };
                code_index::CodeIndexStore::check_snapshot_coverage(
                    &db,
                    &strings("paths")?,
                    &strings("scopes")?,
                    offset,
                    limit,
                    |path| !self.config.block_sensitive_paths || !is_sensitive_path(path),
                )?
            }
            _ => unreachable!(),
        };

        value["target_commit"] = json!(self.commit);
        bounded_json_result(value, self.config.max_result_chars, language)
    }
}

fn blocked_symbol(language: Language) -> GitError {
    GitError::Message(localized(
        language,
        "已拒绝读取敏感路径中的符号",
        "Blocked access to a symbol in a sensitive file",
    ).into())
}

/// 调用点是独立的源码证据，可能来自与邻居定义不同的文件。
pub(crate) fn visible_trace_hop(hop: &code_index::TraceHop) -> bool {
    !is_sensitive_path(&hop.file_path)
        && hop.call_sites.as_ref().is_none_or(|site| !is_sensitive_path(&site.file_path))
}

fn clamp_range(total_lines: usize, start: Option<usize>, end: Option<usize>) -> (usize, usize) {
    if total_lines == 0 {
        return (1, 0);
    }
    let start = start.unwrap_or(1).clamp(1, total_lines);
    let end = end.unwrap_or(total_lines).clamp(start, total_lines);
    let end = end.min(start + READ_LINES_MAX_LINES - 1).min(total_lines);
    (start, end)
}

fn truncate_chars(text: &str, limit: usize, language: Language) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let truncated: String = text.chars().take(limit).collect();
    match language {
        Language::ZhCn => format!("{truncated}\n…（结果过长，已截断）"),
        Language::En => format!("{truncated}\n… (result too long; truncated)"),
    }
}

fn bounded_json_result(mut value: Value, limit: usize, language: Language) -> Result<String> {
    for key in ["signature", "docstring"] {
        if let Some(text) = value[key].as_str() {
            value[key] = json!(text.chars().take(1_200).collect::<String>());
        }
    }
    loop {
        let text = serde_json::to_string(&value).map_err(|e| GitError::Message(e.to_string()))?;
        if text.chars().count() <= limit {
            return Ok(text);
        }
        if let Some(results) = value["results"].as_array_mut().filter(|r| r.len() > 1) {
            results.pop();
            // 预算截断同样改变可见页长；沿用原 next_offset 会跳过本页未发出的记录。
            let returned = results.len() as u64;
            if value.get("next_offset").is_some() {
                value["next_offset"] = json!(value["offset"].as_u64().unwrap_or(0).saturating_add(returned));
            }
            if value.get("has_more").is_some() {
                value["has_more"] = json!(true);
            }
            continue;
        }
        let count = value["callers"]
            .as_array()
            .map_or(0, Vec::len)
            .max(value["callees"].as_array().map_or(0, Vec::len));
        if count > 1 {
            for key in ["callers", "callees"] {
                if let Some(items) = value[key].as_array_mut() {
                    items.truncate(count - 1);
                }
            }
            value["has_more"] = json!(true);
            continue;
        }
        if let Some(lines) = value["source"]["lines"].as_array_mut().filter(|l| !l.is_empty()) {
            if lines.len() > 1 {
                lines.pop();
            } else {
                lines[0] = json!(
                    lines[0]
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .take(800)
                        .collect::<String>()
                );
                value["source"]["truncated"] = json!(true);
                let text =
                    serde_json::to_string(&value).map_err(|e| GitError::Message(e.to_string()))?;
                if text.chars().count() <= limit {
                    return Ok(text);
                }
                return Err(GitError::Message(
                    localized(
                        language,
                        "索引结果超过单次预算，请缩小范围或使用 read_lines 分段读取",
                        "Index result exceeds per-call budget; narrow scope or use read_lines",
                    )
                    .into(),
                ));
            }
            value["source"]["truncated"] = json!(true);
            continue;
        }
        return Err(GitError::Message(
            localized(
                language,
                "索引结果超过单次预算，请缩小范围或使用 read_lines 分段读取",
                "Index result exceeds per-call budget; narrow scope or use read_lines",
            )
            .into(),
        ));
    }
}

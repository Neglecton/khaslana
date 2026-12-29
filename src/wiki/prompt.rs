//! Code Wiki 提示词构建与目录大纲容错 JSON 规范化。
//!
//! 关键约束：
//! 1. 全站输出语言严格锁定为 `wiki_state.language`（通过 `TaskLanguages { system, output }` 注入）；
//! 2. 允许 GFM 表格与 Callout 引用块，**显式禁止 `mermaid` 代码块与非白名单外链**；
//! 3. `ChatClient` 不依赖专有 `response_format`，大纲使用「容错 JSON 提取 + 本地规范化校验」。

use std::collections::{HashMap, HashSet};
use std::path::Path;

use git2::Repository;
use serde::{Deserialize, Serialize};

use crate::ai::client::AgentChatMessage;
use crate::ai::prompt::{ChatMessage, ChatRole};
use crate::code_index::find_symbol_candidates;
use crate::language::{Language, TaskLanguages};
use crate::types::domain_ui_resources;
use crate::types::Result;

use super::symbol_lens::SymbolLensModel;
use super::{
    ModuleCluster, RepoClusterGraph, WIKI_PROMPT_VERSION, WikiPageKind, WikiPageRecord,
    WikiPageStatus, is_sensitive_path, now_unix_millis, wiki_error,
};

const MAX_OUTLINE_PAGES: usize = 16;
const MAX_CLUSTER_SUMMARY_CHARS: usize = 24_000;
const MAX_GLOSSARY_CHARS: usize = 1_500;

/// 大纲规划模型返回的原始 JSON 结构。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RawWikiOutline {
    #[serde(default)]
    pub project_summary: String,
    #[serde(default)]
    pub pages: Vec<RawWikiOutlinePage>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RawWikiOutlinePage {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub parent_slug: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub cluster_ids: Vec<String>,
    #[serde(default)]
    pub owned_files: Vec<String>,
    #[serde(default)]
    pub focus_symbols: Vec<String>,
}

/// 从模型回复中容错提取首个完整 JSON 对象，并执行全部本地业务规范化。
///
/// 规范化保证：
/// - 必有且仅有一个 `overview` 页（`slug = "overview"` 位于索引 0）；
/// - 总页数钳制在 `1..=16`，仅允许 `overview` / `module` 两类；
/// - `slug` 规范化为唯一 `[a-z0-9-]`（空或全中文回退 `module-N`）；
/// - `parent_slug` 校验存在性、层级深度 ≤ 2 并消除环；
/// - `owned_files` 与 `focus_symbols` 剔除 Commit Tree / 快照索引中不存在的幻觉项，并补齐绑定簇的核心文件。
pub fn parse_and_normalize_outline(
    raw_response: &str,
    repo: &Repository,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    cluster_graph: &RepoClusterGraph,
    output_language: Language,
) -> Result<(String, Vec<WikiPageRecord>)> {
    let json_text = extract_first_json_object(raw_response).ok_or_else(|| {
        wiki_error(
            domain_ui_resources::WIKI_OUTLINE_PARSE_FAILED,
            &[("error", "no valid JSON object found")],
        )
    })?;
    let parsed: RawWikiOutline = serde_json::from_str(&json_text).map_err(|err| {
        wiki_error(
            domain_ui_resources::WIKI_OUTLINE_PARSE_FAILED,
            &[("error", &err.to_string())],
        )
    })?;
    if parsed.pages.is_empty() {
        return Err(wiki_error(
            domain_ui_resources::WIKI_OUTLINE_PARSE_FAILED,
            &[("error", "outline pages array is empty")],
        ));
    }

    let oid = crate::git::object_id::full_oid(repo.object_format(), commit_oid)?;
    let tree = repo.find_commit(oid)?.tree()?;
    let cluster_by_id: HashMap<&str, &ModuleCluster> = cluster_graph
        .clusters
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();

    // 1. 提取/合成唯一 overview 页 + 其余 module 页（钳制 MAX_OUTLINE_PAGES）。
    let mut raw_overview: Option<RawWikiOutlinePage> = None;
    let mut raw_modules: Vec<RawWikiOutlinePage> = Vec::new();
    for page in parsed.pages {
        let is_overview = page.kind.eq_ignore_ascii_case("overview")
            || page.slug.eq_ignore_ascii_case("overview");
        if is_overview && raw_overview.is_none() {
            raw_overview = Some(page);
        } else {
            raw_modules.push(page);
        }
    }
    raw_modules.truncate(MAX_OUTLINE_PAGES.saturating_sub(1));

    let overview_raw = raw_overview.unwrap_or_else(|| RawWikiOutlinePage {
        slug: "overview".into(),
        parent_slug: None,
        title: match output_language {
            Language::ZhCn => "项目总览与架构分层".into(),
            Language::En => "Project Overview & Architecture".into(),
        },
        kind: "overview".into(),
        summary: parsed.project_summary.clone(),
        cluster_ids: Vec::new(),
        owned_files: Vec::new(),
        focus_symbols: Vec::new(),
    });

    let mut used_slugs: HashSet<String> = HashSet::new();
    let mut old_to_new_slug: HashMap<String, String> = HashMap::new();
    let mut ordered_raw: Vec<(String, Option<String>, WikiPageKind, RawWikiOutlinePage)> = Vec::new();

    used_slugs.insert("overview".to_string());
    if !overview_raw.slug.trim().is_empty() {
        old_to_new_slug.insert(overview_raw.slug.trim().to_string(), "overview".to_string());
    }
    ordered_raw.push((
        "overview".to_string(),
        None,
        WikiPageKind::Overview,
        overview_raw,
    ));

    for (idx, item) in raw_modules.into_iter().enumerate() {
        let normalized_slug = unique_slug(&item.slug, &item.title, idx + 1, &mut used_slugs);
        if !item.slug.trim().is_empty() {
            old_to_new_slug.insert(item.slug.trim().to_string(), normalized_slug.clone());
        }
        let raw_parent = item
            .parent_slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        ordered_raw.push((normalized_slug, raw_parent, WikiPageKind::Module, item));
    }

    // 2. 校验 parent_slug（存在性 + 层级深度 ≤ 2 + 破环）：只允许指向已存在的顶层 module 页，禁止指向 overview/自身/二级页。
    let mut parent_map: HashMap<String, Option<String>> = HashMap::new();
    for (slug, raw_parent, kind, _) in &ordered_raw {
        if *kind == WikiPageKind::Overview {
            parent_map.insert(slug.clone(), None);
            continue;
        }
        let mapped = raw_parent
            .as_deref()
            .and_then(|p| old_to_new_slug.get(p).cloned().or_else(|| used_slugs.contains(p).then(|| p.to_string())))
            .filter(|p| p != slug && p != "overview" && used_slugs.contains(p));
        parent_map.insert(slug.clone(), mapped);
    }
    // 破环与钳深度为 2：若父节点自己也有父节点，则当前节点挂回根。
    let resolved_parents: HashMap<String, Option<String>> = parent_map
        .iter()
        .map(|(slug, parent)| {
            let clean = parent
                .as_ref()
                .filter(|p| parent_map.get(*p).and_then(|gp| gp.as_ref()).is_none())
                .cloned();
            (slug.clone(), clean)
        })
        .collect();

    // 3. 构造最终 `WikiPageRecord`，过滤幻觉路径与幻觉符号，并补齐绑定簇核心文件。
    let now = now_unix_millis();
    let lang_id = output_language.kit_locale().to_string();
    let mut pages = Vec::with_capacity(ordered_raw.len());
    for (order_index, (slug, _, kind, item)) in ordered_raw.into_iter().enumerate() {
        let valid_clusters: Vec<String> = item
            .cluster_ids
            .into_iter()
            .filter(|cid| cluster_by_id.contains_key(cid.as_str()))
            .collect();

        let mut owned_set: HashSet<String> = HashSet::new();
        let mut owned_files: Vec<String> = Vec::new();
        let mut push_valid_file = |raw: &str| {
            let rel = raw.trim().replace('\\', "/").trim_start_matches("./").to_string();
            if rel.is_empty() || is_sensitive_path(&rel) {
                return;
            }
            if tree
                .get_path(Path::new(&rel))
                .ok()
                .is_some_and(|e| e.kind() == Some(git2::ObjectType::Blob))
                && owned_set.insert(rel.clone())
            {
                owned_files.push(rel);
            }
        };
        for f in &item.owned_files {
            push_valid_file(f);
        }
        for cid in &valid_clusters {
            if let Some(cluster) = cluster_by_id.get(cid.as_str()) {
                // 优先保留排序靠前的核心文件顺序，再补全该簇全部剩余文件（避免第 16 个之后的文件丢失归属与标脏）。
                for f in &cluster.top_files {
                    push_valid_file(f);
                }
                for f in &cluster.all_files {
                    push_valid_file(f);
                }
            }
        }

        // 校验 focus_symbols，剔除快照中不存在的幻觉符号。
        let mut focus_symbols = Vec::new();
        let mut seen_syms = HashSet::new();
        for sym in &item.focus_symbols {
            let trimmed = sym.trim();
            if trimmed.is_empty() {
                continue;
            }
            let verified_qn = snapshot_db.and_then(|db| {
                let cands = find_symbol_candidates(db, trimmed).ok()?;
                cands
                    .iter()
                    .find(|c| c.qualified_name == trimmed)
                    .or_else(|| (cands.len() == 1).then(|| &cands[0]))
                    .filter(|c| !is_sensitive_path(&c.file_path))
                    .map(|c| c.qualified_name.clone())
            });
            if let Some(qn) = verified_qn
                && seen_syms.insert(qn.clone())
            {
                focus_symbols.push(qn);
            }
        }

        let title = if item.title.trim().is_empty() {
            slug.clone()
        } else {
            item.title.trim().to_string()
        };

        pages.push(WikiPageRecord {
            slug: slug.clone(),
            parent_slug: resolved_parents.get(&slug).cloned().flatten(),
            order_index,
            title,
            kind,
            summary: item.summary.trim().to_string(),
            cluster_ids: valid_clusters,
            owned_files,
            focus_symbols,
            status: WikiPageStatus::Pending,
            base_commit_oid: String::new(),
            language: lang_id.clone(),
            model: String::new(),
            prompt_version: WIKI_PROMPT_VERSION,
            markdown: String::new(),
            verified_citations: Vec::new(),
            invalid_citations: Vec::new(),
            error_message: String::new(),
            generated_at_millis: 0,
            updated_at_millis: now,
        });
    }

    Ok((parsed.project_summary.trim().to_string(), pages))
}

/// 构造大纲规划的聊天消息（非工具、单次 JSON 输出）。
pub fn outline_prompts(
    repo_name: &str,
    cluster_graph: &RepoClusterGraph,
    meta_snippets: &[(String, String)],
    languages: TaskLanguages,
    previous_error: Option<&str>,
) -> Vec<ChatMessage> {
    let system = match languages.system {
        Language::ZhCn => format!(
            "你是资深软件架构师，负责为代码仓库规划简洁、准确的 Code Wiki 目录大纲。\n\
             必须严格只输出一个合法 JSON 对象（不要输出任何解释文字），Schema 如下：\n\
             {{\"project_summary\":\"一句话项目定位\",\"pages\":[{{\"slug\":\"overview\",\"parent_slug\":null,\"title\":\"...\",\"kind\":\"overview\",\"summary\":\"...\",\"cluster_ids\":[],\"owned_files\":[\"...\"],\"focus_symbols\":[\"...\"]}}]}}\n\
             硬性规则：\n\
             1. 第一页必须是 kind=\"overview\"、slug=\"overview\" 的项目总览页；其余页 kind 一律为 \"module\"。\n\
             2. 总页数控制在 2~14 页（按仓库真实规模合并相关小模块，不要碎片化）。\n\
             3. slug 仅使用小写字母、数字和连字符（[a-z0-9-]）；parent_slug 最多 2 层或 null。\n\
             4. owned_files 与 focus_symbols 只能填输入骨架中真实存在的路径与符号，禁止编造。\n\
             {}",
            languages.output_instruction()
        ),
        Language::En => format!(
            "You are a senior software architect planning a concise, accurate Code Wiki outline.\n\
             Respond with a single valid JSON object ONLY (no extra prose), matching:\n\
             {{\"project_summary\":\"one-sentence summary\",\"pages\":[{{\"slug\":\"overview\",\"parent_slug\":null,\"title\":\"...\",\"kind\":\"overview\",\"summary\":\"...\",\"cluster_ids\":[],\"owned_files\":[\"...\"],\"focus_symbols\":[\"...\"]}}]}}\n\
             Rules:\n\
             1. First page must be kind=\"overview\" with slug=\"overview\"; all other pages must have kind=\"module\".\n\
             2. Keep total pages between 2 and 14; merge tiny related clusters instead of fragmenting.\n\
             3. Slugs must match [a-z0-9-]; parent_slug depth at most 2 or null.\n\
             4. Only reference real file paths and symbols provided in the cluster skeleton.\n\
             {}",
            languages.output_instruction()
        ),
    };

    let mut user = format!(
        "Repository: {repo_name}\nCommit: {}\nCoverage: {}\n\n",
        cluster_graph.commit_oid, cluster_graph.coverage_summary
    );
    if !meta_snippets.is_empty() {
        user.push_str("## Project Metadata Files\n");
        for (name, body) in meta_snippets {
            user.push_str(&format!("### {name}\n{body}\n\n"));
        }
    }
    user.push_str("## Local Cluster Skeleton\n");
    user.push_str(&format_cluster_graph_summary(
        cluster_graph,
        MAX_CLUSTER_SUMMARY_CHARS,
    ));
    if let Some(err) = previous_error {
        user.push_str(&format!(
            "\nPrevious JSON output failed validation ({err}). Fix the JSON structure and output ONLY the corrected JSON object."
        ));
    }

    vec![
        ChatMessage {
            role: ChatRole::System,
            content: system,
        },
        ChatMessage {
            role: ChatRole::User,
            content: user,
        },
    ]
}

/// 构造总览完成后独立无工具的术语表提炼短请求。
pub fn glossary_summary_prompts(
    overview_markdown: &str,
    pages: &[WikiPageRecord],
    languages: TaskLanguages,
) -> Vec<ChatMessage> {
    let system = match languages.system {
        Language::ZhCn => format!(
            "请从项目总览和目录大纲中提炼一份不超过 1200 字的紧凑术语表与模块职责速查（纯列表，用于保持后续章节口径一致）。\n{}",
            languages.output_instruction()
        ),
        Language::En => format!(
            "Extract a compact glossary and one-line module boundary reference (under 1,200 chars, bullet list) from the overview and outline to keep terminology consistent across pages.\n{}",
            languages.output_instruction()
        ),
    };
    let mut user = String::from("## Outline\n");
    for p in pages {
        user.push_str(&format!("- [{}] {}: {}\n", p.slug, p.title, p.summary));
    }
    user.push_str("\n## Overview Content\n");
    user.push_str(&overview_markdown.chars().take(6_000).collect::<String>());
    vec![
        ChatMessage {
            role: ChatRole::System,
            content: system,
        },
        ChatMessage {
            role: ChatRole::User,
            content: user,
        },
    ]
}

/// 截断术语表确保符合 ≤ 1.5KB 上限。
pub fn clamp_glossary(text: &str) -> String {
    text.trim().chars().take(MAX_GLOSSARY_CHARS).collect()
}

/// 构造模块页 / 总览页 Agentic 撰写的初始对话消息。
///
/// 针对 `Overview`（项目定位、架构分层、跨模块导航与全局约束，预喂元信息文件）与
/// `Module`（模块职责边界、数据结构、关键调用流与防回归守卫）使用差异化 System Prompt。
pub fn page_generation_messages(
    page: &WikiPageRecord,
    all_pages: &[WikiPageRecord],
    cluster_graph: &RepoClusterGraph,
    glossary: &str,
    meta_snippets: &[(String, String)],
    incremental_diff: Option<(&str, &str)>,
    languages: TaskLanguages,
) -> Vec<AgentChatMessage> {
    let system = match (page.kind, languages.system) {
        (WikiPageKind::Overview, Language::ZhCn) => format!(
            "你是资深软件架构师，正在为 Code Wiki 撰写「项目总览与架构分层」入口页。\n\
             撰写重点与工具原则：\n\
             - 已为你预置项目元信息（README/构建配置）、全库模块聚类骨架、依赖样本符号与目录表；仅在需要核实真实入口或核心全局约束时按需调用工具（鼓励同轮并行调用）。\n\
             - 重点呈现：1) 项目定位与技术栈；2) 顶层架构分层与核心运行入口；3) 模块职责与跨模块协作导航表（每一行尽量使用 `[模块名](klado-wiki://slug)` 链接到子章节）；4) 全局状态边界与防回归约束。\n\
             - 不要陷入单一函数的逐行细节，把细部实现留给各模块子页。\n\
             排版与引文硬性要求（Markdown）：\n\
             1. 允许使用标题、列表、引用块（突出关键架构约束）、围栏代码块和 GFM 表格。\n\
             2. 严禁输出 ```mermaid 代码块，也不要写外部 http/https/file/javascript 链接。\n\
             3. 关键源码、符号与子章节使用标准内部引文（空格或泛型请做百分号编码）：\n\
                - 源码行区间：`[说明](klado-src://src/tasks.rs#L42-L68)`\n\
                - 代码符号：`[TaskExecutor](klado-sym://khaslana::tasks::TaskExecutor)`\n\
                - 站内章节：`[目标页](klado-wiki://slug)`\n\
             4. 保持精炼清晰（约 700~1600 字），禁止猜测未读过的源码。\n\
             {}",
            languages.output_instruction()
        ),
        (WikiPageKind::Overview, Language::En) => format!(
            "You are a senior software architect writing the Code Wiki Project Overview & Architecture entry page.\n\
             Focus & working principles:\n\
             - Project metadata (README/build manifests), full module cluster skeletons, dependency sample symbols, and the Wiki directory are pre-fed; call tools only to verify entry points or critical global invariants (batch independent calls).\n\
             - Emphasize: 1) Project purpose & tech stack; 2) High-level architectural layers & entry points; 3) Module responsibility & collaboration navigation table (linking child pages via `[Module](klado-wiki://slug)`); 4) Global state boundaries & invariants.\n\
             - Keep function-level minutiae in individual module pages.\n\
             Formatting & citation requirements (Markdown):\n\
             1. Use headings, lists, blockquotes (for key invariants), fenced code blocks, and GFM tables.\n\
             2. NEVER output ```mermaid code blocks or external http/https/file/javascript links.\n\
             3. Cite verified code and Wiki pages with internal URIs (percent-encode spaces or generics):\n\
                - Source lines: `[label](klado-src://src/tasks.rs#L42-L68)`\n\
                - Symbol: `[TaskExecutor](klado-sym://khaslana::tasks::TaskExecutor)`\n\
                - Wiki page: `[Target](klado-wiki://slug)`\n\
             4. Stay concise (~700-1600 words equivalent) and never guess unread code.\n\
             {}",
            languages.output_instruction()
        ),
        (WikiPageKind::Module, Language::ZhCn) => format!(
            "你是资深架构文档工程师，正在为 Code Wiki 撰写精准、结构清晰的模块级技术文档。\n\
             工具与工作原则：\n\
             - 已为你预置模块骨架、符号定位（`file:Lstart-Lend`）、跨模块依赖样本符号与目录表；仅在需要核实关键实现、约束与行号时按需调用工具（鼓励同轮并行调用）。\n\
             - 禁止猜测未读过的源码，也不要调用工具读取无关目录。\n\
             排版与引文硬性要求（Markdown）：\n\
             1. 允许使用标题、列表、引用块（用于突出核心架构约束/防回归规则）、围栏代码块和 GFM 表格（用于职责表、状态表、配置表）。\n\
             2. 严禁输出 ```mermaid 代码块，也不要写外部 http/https/file/javascript 链接。\n\
             3. 关键源码和符号必须使用标准内部引文（空格或泛型请做百分号编码）：\n\
                - 源码行区间：`[说明](klado-src://src/tasks.rs#L42-L68)`\n\
                - 代码符号：`[TaskExecutor](klado-sym://khaslana::tasks::TaskExecutor)`\n\
                - 站内章节：`[目标页](klado-wiki://slug)`\n\
             4. 保持精炼可读（约 600~1800 字），聚焦本模块职责边界、核心数据结构、关键流程、上下游协作与防回归约束，避免大段粘贴源码。\n\
             {}",
            languages.output_instruction()
        ),
        (WikiPageKind::Module, Language::En) => format!(
            "You are a senior software architecture writer producing accurate module-level Code Wiki documentation.\n\
             Working principles:\n\
             - You are pre-fed the module skeleton, symbol locations (`file:Lstart-Lend`), dependency sample symbols, and Wiki directory; call tools only to verify key implementations, invariants, and line ranges (batch independent calls).\n\
             - Never guess unread code or read unrelated directories.\n\
             Formatting & citation requirements (Markdown):\n\
             1. Use headings, lists, blockquotes (for critical invariants/guardrails), fenced code blocks, and GFM tables.\n\
             2. NEVER output ```mermaid code blocks or external http/https/file/javascript links.\n\
             3. Cite verified code and Wiki pages with internal URIs (percent-encode spaces or generics):\n\
                - Source lines: `[label](klado-src://src/tasks.rs#L42-L68)`\n\
                - Symbol: `[TaskExecutor](klado-sym://khaslana::tasks::TaskExecutor)`\n\
                - Wiki page: `[Target](klado-wiki://slug)`\n\
             4. Stay concise (~600-1800 words equivalent), emphasizing module boundaries, data structures, flows, dependencies, and invariants.\n\
             {}",
            languages.output_instruction()
        ),
    };

    let mut user = format!(
        "# Target Page\nSlug: {}\nTitle: {}\nKind: {}\nSummary: {}\n\n",
        page.slug,
        page.title,
        page.kind.as_str(),
        page.summary
    );
    if !meta_snippets.is_empty() {
        user.push_str("## Project Metadata Files\n");
        for (name, body) in meta_snippets {
            user.push_str(&format!("### {name}\n{body}\n\n"));
        }
    }
    if !glossary.trim().is_empty() {
        user.push_str("## Shared Glossary & Boundaries\n");
        user.push_str(glossary);
        user.push_str("\n\n");
    }
    user.push_str("## Wiki Directory (for klado-wiki:// links)\n");
    for p in all_pages {
        user.push_str(&format!("- `{}`: {} — {}\n", p.slug, p.title, p.summary));
    }

    user.push_str("\n## Bound Module Skeleton\n");
    let bound_clusters: Vec<&ModuleCluster> = if page.kind == WikiPageKind::Overview {
        cluster_graph.clusters.iter().collect()
    } else {
        cluster_graph
            .clusters
            .iter()
            .filter(|c| page.cluster_ids.iter().any(|id| id == &c.id))
            .collect()
    };
    for c in bound_clusters {
        user.push_str(&format_single_cluster(c));
    }
    let owned_files: Vec<_> = page.owned_files.iter()
        .filter(|path| !is_sensitive_path(path))
        .map(String::as_str)
        .collect();
    if !owned_files.is_empty() {
        const PROMPT_OWNED_FILES_LIMIT: usize = 30;
        let shown = &owned_files[..owned_files.len().min(PROMPT_OWNED_FILES_LIMIT)];
        let extra = owned_files.len() - shown.len();
        if extra > 0 {
            user.push_str(&format!(
                "\nOwned files (showing {}/{}): {}, ... (+{extra} more)\n",
                shown.len(),
                owned_files.len(),
                shown.join(", ")
            ));
        } else {
            user.push_str(&format!("\nOwned files: {}\n", shown.join(", ")));
        }
    }
    if !page.focus_symbols.is_empty() {
        user.push_str(&format!(
            "Focus symbols: {}\n",
            page.focus_symbols.join(", ")
        ));
    }

    if let Some((old_markdown, diff_summary)) = incremental_diff {
        user.push_str("\n## Incremental Update Mode\n");
        user.push_str(
            "Revise the existing document below to reflect the recent code changes while preserving unaffected structure and accurate citations.\n\n",
        );
        user.push_str("### Recent Diff Summary\n");
        user.push_str(&diff_summary.chars().take(12_000).collect::<String>());
        user.push_str("\n\n### Previous Document\n");
        user.push_str(&old_markdown.chars().take(12_000).collect::<String>());
    }

    vec![
        AgentChatMessage::System(system),
        AgentChatMessage::User(user),
    ]
}

/// 构造单符号 AI 深度解读（4 轮紧预算）的初始对话消息。
pub fn symbol_note_messages(
    lens: &SymbolLensModel,
    glossary: &str,
    languages: TaskLanguages,
) -> Vec<AgentChatMessage> {
    let system = match languages.system {
        Language::ZhCn => format!(
            "你是资深代码分析专家，负责为一个具体类/结构体/方法撰写精炼的深度设计解读（约 300~700 字，Markdown）。\n\
             重点回答：\n\
             1. 设计意图与核心职责（为什么这样设计，而不是泛泛复述签名）；\n\
             2. 关键状态流转、上下游协作与并发/错误边界约束（可用引用块突出防回归要点）；\n\
             3. 必要时用标准内部引文 `[label](klado-src://path#Lstart-Lend)` 或 `[Sym](klado-sym://qn)`。\n\
             严禁输出 ```mermaid 代码块或外部链接。初始上下文已含定义源码与 1 跳调用链，如无必要可直接输出结论。\n\
             {}",
            languages.output_instruction()
        ),
        Language::En => format!(
            "You are a senior code analyst writing a concise deep-dive design note (~300-700 words, Markdown) for a specific class, struct, or method.\n\
             Focus on:\n\
             1. Design rationale and core responsibility (why it exists, not just restating the signature);\n\
             2. Key state transitions, caller/callee collaboration, and concurrency/error invariants (use blockquotes for guardrails);\n\
             3. Cite source lines or symbols via `[label](klado-src://path#Lstart-Lend)` or `[Sym](klado-sym://qn)`.\n\
             NEVER output ```mermaid blocks or external links. Definition source and 1-hop calls are already provided; only call tools if needed.\n\
             {}",
            languages.output_instruction()
        ),
    };

    let mut user = format!(
        "# Target Symbol\nKind: {}\nName: {}\nQualified Name: {}\nLocation: {}:{}-{}\nSignature: {}\n",
        lens.label, lens.name, lens.qualified_name, lens.file_path, lens.start_line, lens.end_line, lens.signature
    );
    if !lens.docstring.trim().is_empty() {
        user.push_str(&format!("Docstring:\n{}\n\n", lens.docstring));
    }
    if !glossary.trim().is_empty() {
        user.push_str(&format!("## Shared Glossary\n{glossary}\n\n"));
    }
    if !lens.callers.is_empty() {
        user.push_str("## Inbound Callers (1-hop)\n");
        for c in lens.callers.iter().filter(|c| !is_sensitive_path(&c.file_path)) {
            user.push_str(&format!("- {} ({})\n", c.qualified_name, c.file_path));
        }
    }
    if !lens.callees.is_empty() {
        user.push_str("## Outbound Callees (1-hop)\n");
        for c in lens.callees.iter().filter(|c| !is_sensitive_path(&c.file_path)) {
            user.push_str(&format!("- {} ({})\n", c.qualified_name, c.file_path));
        }
    }
    if !lens.members.is_empty() {
        user.push_str("## Members\n");
        for m in lens.members.iter().take(20) {
            user.push_str(&format!("- {} (L{})\n", m.name, m.start_line));
        }
    }
    if !lens.source_lines.is_empty() {
        user.push_str("\n## Definition Source\n```\n");
        for (idx, line) in lens.source_lines.iter().enumerate() {
            user.push_str(&format!("{:>5} | {}\n", lens.start_line as usize + idx, line));
        }
        user.push_str("```\n");
    }

    vec![
        AgentChatMessage::System(system),
        AgentChatMessage::User(user),
    ]
}

/// 容错提取模型回复中的首个括号配对完整的 JSON 对象（支持剥离 ```json 围栏与前后闲聊文字）。
pub fn extract_first_json_object(raw: &str) -> Option<String> {
    let stripped = crate::ai::strip_code_fence(raw.trim());
    let text = stripped.as_str();
    let start = text.find('{')?;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in text[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(text[start..=start + offset].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

fn unique_slug(raw_slug: &str, title: &str, fallback_index: usize, used: &mut HashSet<String>) -> String {
    let clean = sanitize_slug(raw_slug);
    let base = if !clean.is_empty() && clean != "overview" {
        clean
    } else {
        let from_title = sanitize_slug(title);
        if !from_title.is_empty() && from_title != "overview" {
            from_title
        } else {
            format!("module-{fallback_index}")
        }
    };
    if used.insert(base.clone()) {
        return base;
    }
    for n in 2usize.. {
        let candidate = format!("{base}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

fn sanitize_slug(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = true;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

fn format_cluster_graph_summary(graph: &RepoClusterGraph, budget_chars: usize) -> String {
    let mut out = String::new();
    for cluster in &graph.clusters {
        let piece = format_single_cluster(cluster);
        if out.chars().count() + piece.chars().count() > budget_chars {
            break;
        }
        out.push_str(&piece);
    }
    out
}

fn format_single_cluster(c: &ModuleCluster) -> String {
    let mut s = format!(
        "### {} (id={}, files={}, symbols={}, tests={})\n",
        c.suggested_name, c.id, c.file_count, c.symbol_count, c.test_file_count
    );
    let format_sym = |qn: &str| -> String {
        match c.symbol_locations.get(qn) {
            Some(loc) => format!("{qn} ({loc})"),
            None => qn.to_string(),
        }
    };
    if !c.top_files.is_empty() {
        s.push_str(&format!("- Top files: {}\n", c.top_files.join(", ")));
    }
    if !c.entry_symbols.is_empty() {
        let items: Vec<String> = c.entry_symbols.iter().map(|q| format_sym(q)).collect();
        s.push_str(&format!("- Entry symbols: {}\n", items.join(", ")));
    }
    if !c.hub_symbols.is_empty() {
        let items: Vec<String> = c.hub_symbols.iter().map(|q| format_sym(q)).collect();
        s.push_str(&format!("- Hub symbols: {}\n", items.join(", ")));
    }
    if !c.key_types.is_empty() {
        let items: Vec<String> = c.key_types.iter().map(|q| format_sym(q)).collect();
        s.push_str(&format!("- Key types: {}\n", items.join(", ")));
    }
    let format_dep = |d: &super::ModuleDepEdge| -> String {
        if d.sample_symbols.is_empty() {
            format!("{}({})", d.target_cluster_id, d.edge_count)
        } else {
            let samples: Vec<&str> = d.sample_symbols.iter().take(4).map(String::as_str).collect();
            format!(
                "{}({}; via: {})",
                d.target_cluster_id,
                d.edge_count,
                samples.join(", ")
            )
        }
    };
    if !c.outbound_deps.is_empty() {
        let deps: Vec<String> = c.outbound_deps.iter().take(5).map(format_dep).collect();
        s.push_str(&format!("- Outbound deps: {}\n", deps.join(", ")));
    }
    if !c.inbound_deps.is_empty() {
        let deps: Vec<String> = c.inbound_deps.iter().take(4).map(format_dep).collect();
        s.push_str(&format!("- Inbound callers: {}\n", deps.join(", ")));
    }
    if !c.coverage_note.is_empty() {
        s.push_str(&format!("- Coverage note: {}\n", c.coverage_note));
    }
    s.push('\n');
    s
}

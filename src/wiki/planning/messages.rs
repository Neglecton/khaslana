//! 规划是后台任务。错误保留消息身份，预览在显示处按界面语言解析。
use crate::ui_i18n::UiMessage;

macro_rules! messages {
    ($($id:ident, $key:literal, $zh:literal, $en:literal;)*) => {
        $(pub(super) const $id: UiMessage = UiMessage::new(concat!("wiki.planning.", $key), $zh, $en);)*
        #[cfg(test)]
        pub(super) const ALL: &[UiMessage] = &[$($id),*];
    };
}

messages! {
    SPLIT_SHORTEN, "split_shorten", "上次输出超限。缩短子页摘要，只保留各功能的关键依据，返回完整的直接子页列表。", "The last response was truncated. Shorten summaries, keep key evidence per feature and return the complete list of direct children.";
    SPLIT_TARGET, "split_target", "请选择已挂载且尚无子项的功能章节。", "Choose a feature chapter in the catalog that has no children yet.";
    SPLIT_DEPTH, "split_depth", "该章节已达到目录深度上限。请先在知识目录设置中增加深度。", "This chapter is at the depth limit. Increase the depth in catalog settings first.";
    SPLIT_ITEMS, "split_items", "没有找到可独立成文的多个功能。请保留当前章节，或调整规划要求后重试。", "No distinct features were found for separate pages. Keep the chapter or revise the planning instructions and retry.";
    PREPARING, "preparing", "正在核对提交与规划范围…", "Checking the commit and planning scope…";
    EXPLORING, "exploring", "正在探索项目结构与业务入口…", "Exploring project structure and entry points…";
    ORGANIZING, "organizing", "正在根据已查证的文件组织目录…", "Organizing the catalog from verified files…";
    EXPANDING, "expanding", "正在补全「{title}」的子目录…", "Completing the {title} subtree…";
    CORRECTING, "correcting", "正在修正目录建议，第 {attempt} 次…", "Revising the catalog proposal, attempt {attempt}…";
    CHECKING, "checking", "正在核对目录结构、引用和文档变更…", "Validating the directory, references and document changes…";
    STRATEGY, "strategy", "目录策略无效，或自定义策略缺少具体要求。", "Invalid catalog strategy or missing custom instructions.";
    DEPTH, "depth", "目录深度须为 1 至 8 层。", "Catalog depth must be between 1 and 8.";
    SCOPE, "scope", "路径无效、在目标提交中不存在或超出所选范围。请检查所选路径。", "A path is invalid, missing from the target commit or outside the selected scope. Check the selected paths.";
    EMPTY, "empty", "所选范围内没有可分析的文件。请调整所选路径。", "No files can be analyzed within the selected scope. Adjust the selected paths.";
    INVALID_TEXT, "invalid_text", "标题、摘要或理由为空、过长或包含空字符。", "A title, summary or reason is empty, too long or contains a null character.";
    SOURCE, "source", "仓库、提交或目录版本已变化，请重新预览。", "The repository, commit or catalog version changed. Preview again.";
    CONFIG, "config", "规划配置已变化，请重新预览。", "The planning settings changed. Preview again.";
    VERSION, "version", "文档身份、正文版本或生成要求已变化，请重新预览。", "Document identities, content versions or specifications changed. Preview again.";
    INCOMPLETE, "incomplete", "目录尚未完成或预览已变化，请重新预览。", "Planning is incomplete or the preview has changed. Preview again.";
    SCHEMA, "schema", "AI 未返回完整、有效的目录树。请使用包含 items 数组的 JSON 对象，避免多余或重复字段。", "The AI did not return a valid complete catalog. Use a JSON object with an items array and no extra or duplicate fields.";
    NODE, "node", "请精简目录层级和节点数量。仅一级分组可请求补全，最多 8 组。", "Reduce catalog depth or size. Only top-level groups can request expansion, up to 8 groups.";
    DOCUMENT, "document", "请选择有效的文档模板。单文件模板只能引用一个文件。", "Choose a valid page template. The file template needs exactly one file.";
    REUSE, "reuse", "请仅复用候选中的旧文档，每篇只能挂载一次。", "Use only the available existing pages, each at most once.";
    SPEC, "spec", "修改旧页的生成要求须保留至少一个原依据，且不能超出原范围。", "Keep an original file and stay within the original scope when changing a page specification.";
    EVIDENCE, "evidence", "每篇新文档至少要引用一个本次工具查到的文件，请使用完整的仓库相对路径。", "Each new page needs a file observed by the tools in this session. Use full repository-relative paths.";
    NO_EVIDENCE, "no_evidence", "未通过只读工具查到可用文件。请检查模型是否支持工具调用、所选范围和工具预算。", "No usable files were found through read-only tools. Check model tool support, scope and tool limits.";
    REVOKED, "revoked", "目录规划已中止，请重新预览。", "Planning stopped. Preview the catalog again.";
    REQUEST, "request", "目录规划请求未能完成。请检查 AI 服务和输出长度限制后重试。", "The catalog request did not complete. Check the AI service and output limit before retrying.";
    SHORTEN, "shorten", "上次目录超出输出长度。合并细项，缩短摘要，必要时用 expand 按主题补全。子目录不可再次使用 expand。", "The last catalog exceeded the output limit. Merge details and shorten summaries. Use expand for large topics if needed, never inside a subtree.";
    OVERVIEW, "overview", "项目总览", "Project overview";
    OVERVIEW_FOCUS, "overview_focus", "说明项目用途、入口、整体结构和阅读顺序。", "Describe the project purpose, entry points, structure and reading order.";
    NO_INDEX, "no_index", "缺少可用的提交索引，仅依据允许的文件与入口进行规划。", "No commit index was available. Planning used permitted files and entry points only.";
    LIMITED, "limited", "仅分析所选范围。范围外的引用和关联未核实。", "Analysis was limited to the selected scope. External references and relationships remain unverified.";
    SKIPPED, "skipped", "已忽略 {count} 项未查证的文件引用，每个新页面均保留有效依据。", "Ignored {count} unverified file references. Every new page retains verified evidence.";
    LIFTED, "lifted", "已将 {count} 个页面上移至允许的目录深度。", "Moved {count} pages up to fit the configured depth.";
    BUDGET, "budget", "部分查询结果受分页或预算限制，目录可能未覆盖全部入口。", "Some results were paginated or limited by the budget. The catalog may not cover every entry point.";
    PENDING, "pending", "有 {count} 篇候选文档的业务关系待确认。文件位置已核对，尚未确认调用或分发关系。", "Relationships in {count} candidate documents need review. File locations were checked, but calls and dispatch links are unconfirmed.";
    SPEC_NOTICE, "spec_notice", "有 {count} 项生成要求变更待选择。未选择的文档保留原规格。", "{count} proposed specification changes await selection. Unselected documents keep their current specifications.";
    SUMMARY, "summary", "新增 {added} 篇，保留 {retained} 篇，其中移动 {moved} 篇、改名 {renamed} 篇。移出目录 {removed} 篇，原文保留。生成要求变更提议 {specs} 项。", "Added {added} documents and retained {retained}, including {moved} moved and {renamed} renamed. Removed {removed} from navigation, preserving the originals. Proposed {specs} specification changes.";
}

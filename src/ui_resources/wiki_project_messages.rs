use khaslana::ui_i18n::UiMessage;

macro_rules! resources {
    ($($name:ident, $key:literal, $zh:literal, $en:literal;)+) => {
        $(pub(crate) const $name: UiMessage = UiMessage::new(concat!("wiki.project.", $key), $zh, $en);)+
        #[cfg(test)]
        pub(crate) const ALL: &[UiMessage] = &[$($name),+];
    };
}

resources! {
    KNOWLEDGE, "knowledge", "知识目录", "Knowledge";
    PROJECT, "project", "工程目录", "Project";
    EXPLAIN_FILE, "explain_file", "AI 解读文件", "Explain file with AI";
    FILE_NOTE, "file_note", "查看文件解读", "View file note";
    FILES, "files", "Wiki 文件", "Wiki files";
    SYMBOLS, "symbols", "符号", "Symbols";
    ACTIONS, "actions", "工程目录选项", "Project tree options";
    SHOW_EXTRA, "show_extra", "显示测试、第三方和生成文件", "Show tests, third-party and generated files";
    LOCATE, "locate", "定位当前项", "Locate selection";
    CLEAR_LOCATE, "clear_locate", "清除筛选并定位", "Clear filter and locate";
    COLLAPSE, "collapse", "全部折叠", "Collapse all";
    FOLD, "fold", "折叠 {name}", "Collapse {name}";
    UNFOLD, "unfold", "展开 {name}", "Expand {name}";
    SOURCE, "source", "查看源码", "View source";
    SOURCE_REVISION, "source_revision", "查看引用版本", "View cited version";
    CURRENT, "current", "定位当前版本", "Locate current version";
    MISSING_BASE, "missing_base", "引用的提交不可用", "The cited commit is unavailable";
    COPY, "copy", "复制仓库相对路径", "Copy repository-relative path";
    COPIED, "copied", "已复制仓库相对路径", "Repository-relative path copied";
    LOCATE_KNOWLEDGE, "locate_knowledge", "定位关联知识目录", "Find related pages";
    RELATED, "related", "关联知识目录", "Related pages";
    NO_PAGES, "no_pages", "尚无已验证的关联页面", "No verified page links yet";
    SUMMARY, "summary", "摘要来源 · {page}", "Summary from {page}";
    COMMIT, "commit", "提交 {oid}", "Commit {oid}";
    LANGUAGE, "language", "语言或格式 · {language}", "Language or format · {language}";
    UNKNOWN, "unknown", "未知", "Unknown";
    SUBMODULE, "submodule", "子模块，未展开其内容", "Submodule contents are not included";
    NO_SYMBOLS, "no_symbols", "未发现符号", "No symbols found";
    UNINDEXED, "unindexed", "文件未被索引", "File not indexed";
    UNAVAILABLE, "unavailable", "索引暂不可用", "Index temporarily unavailable";
    OUTGOING, "outgoing", "直接依赖", "Direct dependencies";
    INCOMING, "incoming", "被引用", "Referenced by";
    NO_LINKS, "no_links", "当前索引未发现可显示的关系", "No visible links found in this index";
    MORE, "more", "显示更多", "Show more";
    AMBIGUOUS, "ambiguous", "存在多个同名定义，请选择", "Choose one of the matching definitions";
    MISSING, "missing", "目标在当前提交中不可用", "Target unavailable in this commit";
    HIDDEN, "hidden", "当前项被筛选条件隐藏", "Selection hidden by filters";
    MATCH, "match", "{name} · {path} 第 {line} 行", "{name} · {path}, line {line}";
    FILE_OVERVIEW_BADGE, "file_overview_badge", "文件概览", "FILE";
    FILE_SYMBOLS_COUNT, "file_symbols_count", "{count} 个符号", "{count} symbols";
    FILE_LINKS_COUNT, "file_links_count", "{out} 依赖 · {in} 被引", "{out} deps · {in} refs";
}

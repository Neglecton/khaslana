//! Markdown 渲染模块独立的双语语义消息资源。
use khaslana::ui_i18n::UiMessage;

pub const COPY_CODE: UiMessage =
    UiMessage::new("views.markdown_view.copy_code", "复制", "Copy");
pub const COPY_CODE_TOOLTIP: UiMessage = UiMessage::new(
    "views.markdown_view.copy_code_tooltip",
    "复制代码块内容",
    "Copy code block",
);
pub const MERMAID_FALLBACK_TITLE: UiMessage = UiMessage::new(
    "views.markdown_view.mermaid_fallback_title",
    "Mermaid 图表源码",
    "Mermaid diagram source",
);
pub const MERMAID_FALLBACK_HINT: UiMessage = UiMessage::new(
    "views.markdown_view.mermaid_fallback_hint",
    "应用内以只读源码展示；导出为离线 Markdown 后可在外部阅读器渲染图表",
    "Displayed as source in-app; export offline Markdown to render diagrams externally",
);

#[cfg(test)]
const ALL_MESSAGES: &[UiMessage] = &[
    COPY_CODE,
    COPY_CODE_TOOLTIP,
    MERMAID_FALLBACK_TITLE,
    MERMAID_FALLBACK_HINT,
];

#[cfg(test)]
#[path = "../tests/view_resources.rs"]
mod tests;

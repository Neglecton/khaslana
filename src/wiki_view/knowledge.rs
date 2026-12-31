//! 仓库内的知识目录、筛选和规划草稿。正式目录始终由工作台加载，预览单独展示。

use std::cell::OnceCell;
use std::collections::BTreeSet;

use gpui::{AnyElement, FocusHandle, ScrollStrategy};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use khaslana::ui_i18n::{self, UiMessage, resolve, text};
use khaslana::wiki::planning::{MAX_DEPTH, PlanConfig, PlanPreview, STRATEGIES};

use super::*;
use crate::browse_view::browse_tree_indent;
use crate::ui::components::{list_row_surface, pill_badge};

mod fields;
mod panel;
mod preview;
mod suggestions;
mod tree;
#[path = "../ui_resources/wiki_knowledge_messages.rs"]
mod msg;

use fields::{FilterField, PlanFields};
pub(crate) use tree::{KnowledgeHistory, KnowledgeRow};

#[derive(Clone, Debug, PartialEq, Eq)]
enum PreviewId {
    Plan(String),
    Review(u64),
}

impl WikiTabState {
    fn preview_identity(&self) -> Option<PreviewId> {
        self.split_review.as_ref().map(|review| PreviewId::Review(review.id))
            .or_else(|| self.plan_preview.as_ref().map(|plan| PreviewId::Plan(plan.plan_id.clone())))
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct KnowledgeState {
    pub(crate) open: bool,
    pub(super) split_slug: Option<String>,
    // 失败后允许重试，但不能把同名章节的新挂载当成本次选择。
    split_origin: Option<tree::SplitOrigin>,
    draft: PlanConfig,
    fields: Option<PlanFields>,
    selected_specs: BTreeSet<String>,
    preview_id: Option<PreviewId>,
    preview_offset: usize,
    preview_entries: Vec<preview::Entry>,
    panel_focus: Option<FocusHandle>,
    existing_job: Option<u64>,
    show_prompt: bool,
    return_focus: Option<FocusHandle>,
    pub(super) error: Option<String>,
    pub(super) saved: bool,
    pub(super) preview_failed: bool,
    cancelled: bool,
    filter: Option<FilterField>,
    tree: tree::TreeState,
}

impl KnowledgeState {
    fn change_preview(&mut self, next: Option<PreviewId>) -> bool {
        if self.preview_id == next { return false; }
        self.preview_id = next;
        self.selected_specs.clear();
        self.preview_offset = 0;
        self.preview_entries.clear();
        true
    }

    pub(crate) fn close_plan(&mut self) {
        self.open = false;
        self.split_slug = None;
        self.split_origin = None;
        self.draft = PlanConfig::default();
        self.fields = None;
        self.preview_id = None;
        self.preview_offset = 0;
        self.preview_entries.clear();
        self.panel_focus = None;
        self.existing_job = None;
        self.show_prompt = false;
        self.return_focus = None;
        self.selected_specs.clear();
        self.error = None;
        self.saved = false;
        self.preview_failed = false;
        self.cancelled = false;
    }
}

fn strategy_label(strategy: &str) -> &'static str {
    text(match strategy {
        "auto" => msg::AUTO,
        "menu" => msg::MENU,
        "domain" => msg::DOMAIN,
        "architecture" => msg::ARCHITECTURE,
        "api" => msg::API,
        "workflow" => msg::WORKFLOW,
        "custom" => msg::CUSTOM,
        _ => msg::NO_STRATEGY,
    })
}

impl RepositoryView {
    // 后台结果可以在上一帧控件卸载前替换会话。当前数据和已绘制的面板必须仍对应同一次预览。
    fn accepts_preview_action(&self, tab: Option<RepoTabId>, preview: &PreviewId) -> bool {
        self.active_tab_id() == tab && self.wiki.knowledge.preview_id.as_ref() == Some(preview)
            && self.wiki.preview_identity().as_ref() == Some(preview)
            && self.top_overlay_kind() == crate::TopOverlayKind::None
    }

    /// 左栏显示已应用策略（未应用但已有保存偏好时明确提示）；切换策略只改打开的表单，不读写目录或调用模型。
    fn knowledge_strategy_menu(&self, in_panel: bool, cx: &mut Context<Self>) -> AnyElement {
        let has_saved_pref = !in_panel
            && self.wiki.catalog.strategy.is_empty()
            && (self.wiki.revision.as_ref().and_then(|r| r.data_version).is_some()
                || self.wiki.plan_config != PlanConfig::default());
        let selected = if in_panel {
            self.wiki.knowledge.draft.strategy.clone()
        } else if has_saved_pref {
            self.wiki.plan_config.strategy.clone()
        } else {
            self.wiki.catalog.strategy.clone()
        };
        let saved_label = strategy_label(&selected);
        let display_label: gpui::SharedString = if has_saved_pref {
            ui_i18n::format(msg::SAVED_TREE_LABEL, &[("strategy", saved_label)]).into()
        } else {
            saved_label.into()
        };
        let busy = in_panel && self.active_wiki_job().is_some();
        let title = if in_panel {
            ui_i18n::format(msg::DRAFT_STRATEGY, &[("strategy", saved_label)])
        } else if has_saved_pref {
            ui_i18n::format(msg::SAVED_TREE_TOOLTIP, &[("strategy", saved_label)])
        } else {
            ui_i18n::format(msg::APPLIED_STRATEGY, &[("strategy", saved_label)])
        };
        let view = cx.weak_entity();
        let tab = self.active_tab_id();
        settings_content_button(if in_panel { "wiki-plan-strategy" } else { "wiki-tree-strategy" },
            title.clone(), SettingsButtonTone::Secondary, !busy, cx)
            .h(px(if in_panel { 32.0 } else { 28.0 })).w_full().min_w(px(0.0)).px_2()
            .tooltip(if busy { text(msg::BUSY).to_owned() } else { title })
            .child(div().flex().items_center().w_full().min_w(px(0.0)).gap_1()
                .child(div().flex_1().min_w(px(0.0)).truncate().text_size(px(ui_theme::TYPE_BODY)).child(display_label))
                .child(toolbar_icon_rotated(ToolbarIcon::ChevronRight, ui_theme::CONTENT_SECONDARY, 90.0)))
            .dropdown_menu(move |mut menu, _, _| {
                for key in std::iter::once("auto").chain(STRATEGIES) {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(strategy_label(key)).checked(selected == key)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.active_tab_id() != tab || this.wiki.plan_preview.is_some() || this.wiki.split_review.is_some()
                                    || this.wiki.knowledge.split_slug.is_some() || this.wiki.knowledge.open != in_panel { return; }
                                if !in_panel { this.open_plan_settings(); }
                                this.wiki.knowledge.draft.strategy = key.to_owned();
                                this.wiki.knowledge.saved = false;
                                this.wiki.knowledge.error = None;
                                cx.notify();
                            });
                        }));
                }
                menu
            }).into_any_element()
    }
}

#[cfg(test)]
#[path = "../tests/wiki_knowledge.rs"]
mod tests;

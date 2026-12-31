//! 自动评估只收集本轮生成选择。手动拆分继续使用目录草案的应用流程。

use super::*;
use super::panel::{PREVIEW_SCROLL, caption, heading, notice, panel_content, panel_footer, panel_frame, panel_header, stack};
use crate::wiki_view::review::{EXPIRED, SplitReview};
use gpui::Div;
use gpui_kit::component::{Disableable as _, checkbox::Checkbox};
use khaslana::wiki::catalog::PageSpec;
use std::ops::Range;

// 一个章节的直接子页也可能很多。分页按子页计数，跨页时重复父页说明和同一个选择。
pub(super) const PAGE_SIZE: usize = 12;

pub(super) fn visible_groups(counts: impl Iterator<Item = usize>, offset: usize) -> impl Iterator<Item = (usize, Range<usize>)> {
    let mut start = 0;
    counts.enumerate().filter_map(move |(index, count)| {
        let first = offset.saturating_sub(start);
        let end = offset.saturating_add(PAGE_SIZE).saturating_sub(start).min(count);
        start += count;
        (first < end).then_some((index, first..end))
    })
}

#[derive(Clone, Copy)]
struct Session {
    tab: RepoTabId,
    id: u64,
}

impl Session {
    fn matches(self, view: &RepositoryView) -> bool {
        view.main_mode == MainMode::Wiki && view.wiki.knowledge.open
            && view.accepts_preview_action(Some(self.tab), &PreviewId::Review(self.id))
    }

    fn control(self, name: &str) -> String {
        format!("wiki-review-{}-{}-{name}", self.tab.0, self.id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Choice { Cancel, KeepAll, Split }

impl Choice {
    pub(super) fn disabled(self, blocker: Option<UiMessage>, batch: bool, selected: &BTreeSet<String>) -> Option<UiMessage> {
        match self {
            Self::Cancel => None,
            Self::KeepAll => blocker,
            Self::Split => blocker.or((batch && selected.is_empty()).then_some(msg::REVIEW_NONE_SELECTED)),
        }
    }
}

fn child_details(spec: &PageSpec) -> Div {
    stack().gap_1().pl(px(browse_tree_indent(1)))
        .child(heading(spec.title.clone()).min_w(px(0.)).whitespace_normal().text_size(px(ui_theme::TYPE_BODY)))
        .child(caption(spec.summary.clone()))
        .child(if spec.evidence.is_empty() { notice(text(msg::NO_EVIDENCE)) } else {
            caption(preview::path_summary(ui_i18n::language(), &spec.evidence, msg::EVIDENCE, msg::EVIDENCE_SAMPLE))
                .text_size(px(ui_theme::TYPE_META))
        })
}

impl RepositoryView {
    fn review_disabled_reason(&self, review: &SplitReview) -> Option<UiMessage> {
        self.split_disabled_reason().or_else(|| {
            (review.proposals.is_empty() || (!review.batch && review.proposals.len() != 1)
                || !self.review_is_current(review)).then_some(EXPIRED)
        })
    }

    fn finish_split_review(&mut self, session: Session, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        if !session.matches(self) { return; }
        let focus = self.wiki.knowledge.return_focus.clone();
        if choice == Choice::Cancel {
            self.dismiss_wiki_plan();
        } else {
            let Some(review) = self.wiki.split_review.as_deref() else { return };
            if choice.disabled(self.review_disabled_reason(review), review.batch, &review.selected).is_some() { return; }
            if choice == Choice::Split && !review.batch && let Some(review) = self.wiki.split_review.as_deref_mut() {
                review.selected.insert(review.proposals[0].slug().to_owned());
            }
            self.resolve_split_review(session.id, choice == Choice::KeepAll);
        }
        if !self.wiki.knowledge.open && self.top_overlay_kind() == crate::TopOverlayKind::None {
            window.focus(focus.as_ref().unwrap_or(&self.shell_focus), cx);
        }
        cx.notify();
    }

    fn review_checkbox(&self, session: Session, slug: &str, title: &str, checked: bool, disabled: Option<UiMessage>, cx: &mut Context<Self>) -> Checkbox {
        let label = ui_i18n::format(msg::REVIEW_CHAPTER, &[("title", title)]);
        let slug = slug.to_owned();
        // 项目的 checkbox_row 只接收静态 ID 和标签。用 Kit 受控复选框让整段动态标题可点击、可换行。
        Checkbox::new(session.control(&format!("chapter-{slug}")))
            .debug_selector(|| format!("wiki-suggestion-chapter-{slug}"))
            .checked(checked).disabled(disabled.is_some()).accessibility_label(label.clone())
            .tooltip(text(disabled.unwrap_or(msg::REVIEW_BATCH_HINT)))
            .w_full().min_w(px(0.)).px_2().py_2().rounded(px(ui_theme::RADIUS_SM))
            .bg(rgb(if checked { ui_theme::PRIMARY_SUBTLE } else { ui_theme::WB_SECTION_HEADER }))
            .when(disabled.is_none(), |row| row.cursor_pointer()
                .hover(|style| style.bg(rgb(if checked { ui_theme::LIST_ROW_SELECTED_BG } else { ui_theme::WB_ROW_HOVER })))
                .active(|style| style.bg(rgb(ui_theme::STATE_HOVER))))
            .child(heading(label).min_w(px(0.)).whitespace_normal().text_size(px(ui_theme::TYPE_BODY))
                .when(disabled.is_some(), |label| label.text_color(rgb(ui_theme::CONTENT_SECONDARY))))
            .on_change(cx.listener(move |this, next: &bool, _, cx| {
                if !session.matches(this) { return; }
                let Some(review) = this.wiki.split_review.as_deref() else { return };
                if !review.batch || this.review_disabled_reason(review).is_some()
                    || !review.proposals.iter().any(|p| p.slug() == slug) { return; }
                let Some(review) = this.wiki.split_review.as_deref_mut() else { return };
                if *next { review.selected.insert(slug.clone()); } else { review.selected.remove(&slug); }
                cx.notify();
            }))
    }

    pub(super) fn render_split_suggestions(&self, focus: &FocusHandle, new_preview: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (Some(tab), Some(review)) = (self.active_tab_id(), self.wiki.split_review.as_deref()) else {
            return div().into_any_element();
        };
        let session = Session { tab, id: review.id };
        let state = &self.wiki.knowledge;
        let handle = self.scroll_handle(PREVIEW_SCROLL);
        if new_preview { handle.set_offset(point(px(0.), px(0.))); }
        let disabled = self.review_disabled_reason(review);
        let batch = review.batch;
        let mut header = panel_header(if batch { msg::REVIEW_BATCH } else { msg::REVIEW_SPLIT });
        if batch {
            header = header.child(pill_badge(ui_i18n::format(msg::REVIEW_COUNT, &[
                ("selected", &review.selected.len().to_string()), ("total", &review.proposals.len().to_string()),
            ]), ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY));
        }
        let counts = review.proposals.iter().map(|proposal| proposal.children().len());
        let total = counts.clone().sum::<usize>();
        if total > PAGE_SIZE { header = header.child(self.preview_pager(total, PAGE_SIZE, cx)); }
        let mut body = stack().gap_3()
            .when(batch, |body| body.child(caption(text(msg::REVIEW_BATCH_HINT))))
            .child(caption(text(if review.generate_children { msg::REVIEW_GENERATE_CHILDREN } else { msg::REVIEW_PENDING_CHILDREN })));
        if let Some(error) = state.error.as_ref().or(self.wiki.error.as_ref()) {
            body = body.child(caption(resolve(error)).text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT)));
        } else if let Some(reason) = disabled {
            body = body.child(notice(text(reason)));
        }
        for (index, range) in visible_groups(counts, state.preview_offset) {
            let proposal = &review.proposals[index];
            let slug = proposal.slug();
            let title = self.wiki.catalog.nodes.iter().find(|node| node.slug.as_deref() == Some(slug))
                .map_or(slug, |node| node.title.as_str());
            let children = proposal.children();
            let mut group = if batch {
                let checkbox = self.review_checkbox(session, slug, title, review.selected.contains(slug), disabled, cx);
                // 只在 Tab 进入屏幕外的复选框时滚动。阅读长证据时，焦点仍在原项也不能把用户拉回去。
                let row = window.use_keyed_state(session.control(&format!("focus-{slug}")), cx,
                    |_, cx| (cx.focus_handle(), std::cell::Cell::new(false)));
                let scroll = handle.clone();
                let anchor = gpui::ScrollAnchor::for_handle(scroll.clone());
                stack().track_focus(&row.read(cx).0).tab_stop(false)
                    .child(checkbox.anchor_scroll(Some(anchor.clone())))
                    .on_children_prepainted(move |bounds, window, cx| {
                        let (focus, previous) = row.read(cx);
                        let active = focus.contains_focused(window, cx);
                        if previous.replace(active) || !active { return; }
                        let viewport = scroll.bounds();
                        if bounds.first().is_some_and(|item| item.origin.y < viewport.origin.y || item.bottom() > viewport.bottom()) {
                            anchor.scroll_to(window, cx);
                        }
                    })
            } else {
                stack().child(heading(ui_i18n::format(msg::SPLIT_TARGET, &[("title", title)])).min_w(px(0.)).whitespace_normal())
            };
            let child_count = if range.len() == children.len() {
                ui_i18n::format(msg::REVIEW_CHILDREN, &[("count", &children.len().to_string())])
            } else {
                ui_i18n::format(msg::REVIEW_CHILD_RANGE, &[("first", &(range.start + 1).to_string()),
                    ("last", &range.end.to_string()), ("total", &children.len().to_string())])
            };
            group = group.child(caption(ui_i18n::format(msg::REVIEW_REASON, &[("reason", proposal.reason())])))
                .child(caption(child_count).font_weight(FontWeight::SEMIBOLD))
                .children(children[range].iter().map(child_details));
            body = body.child(group);
        }
        let mut footer = panel_footer();
        for (choice, name, label, tone) in [
            (Choice::Cancel, "cancel", messages::DIALOG_CANCEL, SettingsButtonTone::Quiet),
            (Choice::KeepAll, "keep", if batch { msg::REVIEW_KEEP_ALL } else { msg::REVIEW_KEEP }, SettingsButtonTone::Secondary),
            (Choice::Split, "confirm", if batch { msg::REVIEW_CONFIRM_BATCH } else { msg::REVIEW_CONFIRM }, SettingsButtonTone::Primary),
        ] {
            let reason = choice.disabled(disabled, batch, &review.selected);
            footer = footer.child(settings_command_button(session.control(name), text(label), tone, reason.is_none(), cx)
                .debug_selector(move || format!("wiki-suggestion-{name}"))
                .tooltip(text(reason.unwrap_or(label)))
                .on_click(cx.listener(move |this, _, window, cx| this.finish_split_review(session, choice, window, cx))));
        }
        panel_frame(focus).tab_group().tab_stop(false)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if !session.matches(this) || event.keystroke.modifiers.modified() { return; }
                let key = event.keystroke.key.as_str();
                if key == "escape" {
                    this.finish_split_review(session, Choice::Cancel, window, cx);
                } else {
                    let scroll = this.scroll_handle(PREVIEW_SCROLL);
                    let y = scroll.offset().y;
                    let max = scroll.max_offset().y;
                    let page = scroll.bounds().size.height * 0.9;
                    let next = match key {
                        "up" => y + px(32.), "down" => y - px(32.),
                        "pageup" => y + page, "pagedown" => y - page,
                        "home" => px(0.), "end" => -max,
                        _ => return,
                    };
                    scroll.set_offset(point(px(0.), next.clamp(-max, px(0.))));
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .child(header)
            .child(panel_content(PREVIEW_SCROLL, handle, body, cx))
            .child(footer).into_any_element()
    }
}

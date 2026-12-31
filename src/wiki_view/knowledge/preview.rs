use super::*;
use super::panel::{PREVIEW_SCROLL, caption, heading, notice, stack};
use gpui::Div;
use khaslana::wiki::catalog::PageSpec;

// 预览行包含可换行的证据和规格对比，按页限制实际创建的控件数量。
const PAGE_SIZE: usize = 32;

#[derive(Clone, Debug)]
pub(super) enum Entry {
    Node(usize, usize),
    Removed(String),
    Spec(String),
}

pub(super) fn preview_entries(preview: &PlanPreview) -> khaslana::Result<Vec<Entry>> {
    let mut entries = Vec::with_capacity(preview.catalog.nodes.len() + preview.diff.removed.len() + preview.spec_changes.len());
    let indices: HashMap<_, _> = preview.catalog.nodes.iter().enumerate().map(|(i, n)| (&n.id, i)).collect();
    let ordered = preview.catalog.depth_first()?;
    if let Some(slug) = &preview.split_slug {
        // 拆分草案仍含整棵正式目录，只截取目标的连续前序区间，并从零开始缩进。
        let mut nodes = ordered.into_iter();
        let (base, parent) = nodes.find(|(_, node)| node.slug.as_ref() == Some(slug)).ok_or_else(workspace_changed)?;
        entries.push(Entry::Node(0, indices[&parent.id]));
        for (depth, node) in nodes.take_while(|(depth, _)| *depth > base) {
            entries.push(Entry::Node(depth - base, indices[&node.id]));
        }
        if entries.len() == 1 { return Err(workspace_changed()); }
        return Ok(entries);
    }
    for (depth, node) in ordered {
        entries.push(Entry::Node(depth, indices[&node.id]));
    }
    entries.extend(preview.diff.removed.iter().cloned().map(Entry::Removed));
    entries.extend(preview.spec_changes.keys().cloned().map(Entry::Spec));
    Ok(entries)
}

// 大仓库中多页可能引用相同的长路径列表，先取样再拼接，避免每帧构造整份清单。
pub(super) fn path_summary(language: Language, paths: &[String], full: UiMessage, sample: UiMessage) -> String {
    const LIMIT: usize = 3;
    if paths.len() <= LIMIT {
        return ui_i18n::format_in(language, full, &[("paths", &paths.join(", "))]);
    }
    ui_i18n::format_in(language, sample, &[("paths", &paths[..LIMIT].join(", ")),
        ("shown", &LIMIT.to_string()), ("count", &paths.len().to_string())])
}

fn spec_details(spec: &PageSpec) -> Div {
    let title = ui_i18n::format(msg::SPEC_TITLE, &[("title", &spec.title), ("template", &spec.template)]);
    let language = ui_i18n::language();
    stack().gap_1().child(caption(title)).child(caption(spec.summary.clone()))
        .when(!spec.roots.is_empty(), |row| row.child(caption(path_summary(language, &spec.roots, msg::SPEC_SCOPE, msg::SPEC_SCOPE_SAMPLE))))
        .when(!spec.evidence.is_empty(), |row| row.child(caption(path_summary(language, &spec.evidence, msg::EVIDENCE, msg::EVIDENCE_SAMPLE))))
}

impl RepositoryView {
    pub(super) fn render_split_preview(&self, slug: &str, planning: Option<&ActiveWikiJob>, busy: bool, cx: &mut Context<Self>) -> Div {
        let title = self.wiki.catalog.nodes.iter().find(|node| node.slug.as_deref() == Some(slug))
            .map_or(slug, |node| node.title.as_str());
        let mut body = stack().gap_3()
            .child(heading(ui_i18n::format(msg::SPLIT_TARGET, &[("title", title)])).min_w(px(0.)).whitespace_normal())
            .child(caption(text(msg::SPLIT_EFFECT)));
        if let Some(job) = planning {
            return body.child(job.progress_panel(&self.wiki.pages, self.ui_language, self.progress_phase));
        }
        if self.wiki.knowledge.cancelled { return body.child(caption(text(msg::SPLIT_CANCELLED))); }
        let Some(preview) = &self.wiki.plan_preview else { return body };
        body = body.child(div().flex().child(pill_badge(
            ui_i18n::format(msg::STAT_ADDED, &[("count", &preview.diff.added.len().to_string())]),
            ui_theme::FEEDBACK_SUCCESS_BG, ui_theme::FEEDBACK_SUCCESS_TEXT,
        )));
        if !preview.reason.is_empty() { body = body.child(caption(ui_i18n::format(msg::PLAN_REASON, &[("reason", &preview.reason)]))); }
        for warning in &preview.warnings { body = body.child(notice(resolve(warning))); }
        self.render_preview_rows(preview, busy, body, cx)
    }

    pub(super) fn render_catalog_preview(&self, preview: &PlanPreview, busy: bool, cx: &mut Context<Self>) -> Div {
        let moved_or_renamed = preview.diff.moved.len().max(preview.diff.renamed.len());
        let mut stats = div().flex().flex_wrap().items_center().gap(px(6.0))
            .child(pill_badge(
                ui_i18n::format(msg::STAT_ADDED, &[("count", &preview.diff.added.len().to_string())]),
                ui_theme::FEEDBACK_SUCCESS_BG, ui_theme::FEEDBACK_SUCCESS_TEXT,
            ))
            .child(pill_badge(
                ui_i18n::format(msg::STAT_RETAINED, &[("count", &preview.diff.retained.len().to_string())]),
                ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY,
            ));
        if moved_or_renamed > 0 {
            stats = stats.child(pill_badge(
                ui_i18n::format(msg::STAT_CHANGED, &[("count", &moved_or_renamed.to_string())]),
                ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY,
            ));
        }
        if !preview.diff.removed.is_empty() {
            stats = stats.child(pill_badge(
                ui_i18n::format(msg::STAT_REMOVED, &[("count", &preview.diff.removed.len().to_string())]),
                ui_theme::FEEDBACK_WARNING_BG, ui_theme::FEEDBACK_WARNING_TEXT,
            ));
        }
        let mut body = stack().gap_3()
            .child(div().flex().flex_col().gap(px(8.0)).p_3().rounded(px(ui_theme::RADIUS_MD))
                .border_1().border_color(rgb(ui_theme::BORDER_MUTED)).bg(rgb(ui_theme::WB_SECTION_HEADER))
                .child(heading(ui_i18n::format(msg::PROPOSED,
                    &[("strategy", strategy_label(&preview.catalog.strategy)), ("commit", preview.catalog.planned_commit_oid.get(..12).unwrap_or(&preview.catalog.planned_commit_oid))])))
                .child(stats.child(pill_badge(
                    ui_i18n::format(msg::STAT_EVIDENCE, &[("count", &preview.evidence_count.to_string())]),
                    ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY,
                )))
                .when(!preview.reason.is_empty(), |header| header.child(caption(ui_i18n::format(
                    msg::PLAN_REASON, &[("reason", &preview.reason)],
                ))))
                .child(caption(resolve(&preview.summary)))
                .child(caption(text(msg::PREVIEW_HINT))));
        for warning in &preview.warnings { body = body.child(notice(resolve(warning))); }
        if !preview.spec_changes.is_empty() {
            body = body.child(notice(ui_i18n::format(msg::SPEC_COUNT, &[
                ("selected", &self.wiki.knowledge.selected_specs.len().to_string()),
                ("total", &preview.spec_changes.len().to_string())])));
        }
        self.render_preview_rows(preview, busy, body, cx)
    }

    pub(super) fn preview_pager(&self, total: usize, size: usize, cx: &mut Context<Self>) -> Div {
        let offset = self.wiki.knowledge.preview_offset;
        let Some(identity) = &self.wiki.knowledge.preview_id else { return div() };
        let tab = self.active_tab_id();
        let mut pager = div().flex().items_center().flex_wrap().gap_2().child(caption(ui_i18n::format(msg::PAGES, &[
            ("page", &(offset / size + 1).to_string()), ("total", &total.div_ceil(size).to_string())])));
        for (id, label, next, enabled) in [
            ("previous", msg::PREVIOUS, offset.saturating_sub(size), offset > 0),
            ("next", msg::NEXT, offset + size, offset + size < total),
        ] {
            let preview = identity.clone();
            let button_id = match &preview {
                PreviewId::Review(session) => format!("wiki-review-{session}-{id}"),
                PreviewId::Plan(_) => format!("wiki-plan-{id}"),
            };
            pager = pager.child(settings_command_button(button_id, text(label), SettingsButtonTone::Secondary, enabled, cx)
                .tooltip(text(if enabled { label } else { msg::BOUNDARY }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if !enabled || !this.accepts_preview_action(tab, &preview) || this.wiki.knowledge.preview_offset != offset { return; }
                    let state = &mut this.wiki.knowledge;
                    state.preview_offset = next;
                    if matches!(preview, PreviewId::Review(_)) && let Some(focus) = &state.panel_focus {
                        window.focus(focus, cx);
                    }
                    this.scroll_handle(PREVIEW_SCROLL).set_offset(point(px(0.0), px(0.0)));
                    cx.notify();
                })));
        }
        pager
    }

    fn render_preview_rows(&self, preview: &PlanPreview, busy: bool, mut body: Div, cx: &mut Context<Self>) -> Div {
        let entries = &self.wiki.knowledge.preview_entries;
        let offset = self.wiki.knowledge.preview_offset;
        if entries.len() > PAGE_SIZE {
            body = body.child(self.preview_pager(entries.len(), PAGE_SIZE, cx));
        }
        for entry in entries.iter().skip(offset).take(PAGE_SIZE) {
            let row = match entry {
                Entry::Node(depth, index) => {
                    let node = &preview.catalog.nodes[*index];
                    let mut item = stack().gap_1().pl(px(browse_tree_indent((*depth).min(MAX_DEPTH))));
                    let mut line = div().flex().items_center().flex_wrap().gap_2().child(heading(node.title.clone()));
                    if let Some(slug) = &node.slug {
                        for (list, message) in [(&preview.diff.added, msg::ADDED), (&preview.diff.retained, msg::RETAINED),
                            (&preview.diff.moved, msg::MOVED), (&preview.diff.renamed, msg::RENAMED),
                            (&preview.unconfirmed, msg::UNCONFIRMED)] {
                            if list.contains(slug) {
                                line = line.child(pill_badge(text(message), ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY));
                            }
                        }
                        item = item.child(line);
                        if preview.diff.renamed.contains(slug) || preview.diff.moved.contains(slug) {
                            if let Some(old) = self.wiki.catalog.nodes.iter().find(|n| n.slug.as_ref() == Some(slug)) {
                                item = item.child(caption(ui_i18n::format(msg::WAS, &[("title", &old.title)])));
                            }
                        }
                        if preview.diff.added.contains(slug) && let Some(spec) = preview.catalog.specs.get(slug) {
                            item = item.child(spec_details(spec));
                        }
                    } else { item = item.child(line); }
                    item
                }
                Entry::Removed(slug) => {
                    let title = self.wiki.catalog.specs.get(slug).map_or(slug.as_str(), |s| &s.title);
                    notice(ui_i18n::format(msg::REMOVED, &[("title", title)]))
                }
                Entry::Spec(slug) => {
                    let proposed = &preview.spec_changes[slug];
                    let label = ui_i18n::format(msg::SELECT_SPEC, &[("title", &proposed.title)]);
                    let key = slug.clone();
                    let plan = preview.plan_id.clone();
                    let switch = self.toggle_switch(format!("wiki-spec-{plan}-{slug}"),
                        self.wiki.knowledge.selected_specs.contains(slug), busy, move |this, selected, _, _| {
                            if this.wiki.plan_preview.as_ref().is_none_or(|p| p.plan_id != plan) { return; }
                            let state = &mut this.wiki.knowledge;
                            if selected { state.selected_specs.insert(key.clone()); } else { state.selected_specs.remove(&key); }
                            state.error = None;
                        }, cx).accessibility_label(label.clone()).tooltip(if busy { text(msg::BUSY) } else { text(msg::SPEC_HINT) });
                    stack().child(div().flex().items_center().gap_2().child(switch).child(caption(label).flex_1()))
                        .when_some(self.wiki.catalog.specs.get(slug), |line, old| line.child(heading(text(msg::CURRENT_SPEC))).child(spec_details(old)))
                        .child(heading(text(msg::PROPOSED_SPEC))).child(spec_details(proposed))
                }
            };
            body = body.child(row);
        }
        body
    }
}

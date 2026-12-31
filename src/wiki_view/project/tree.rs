use super::*;

pub(super) fn visible_rows(wiki: &WikiTabState, query: &str) -> Vec<WikiLeftVirtualRow> {
    let state = &wiki.project;
    let data = &state.data;
    let needle = query.trim().to_lowercase();
    let filtering = !needle.is_empty();
    let mut matches = HashSet::new();
    let mut dirs = HashSet::new();
    if filtering {
        for (path, file) in &data.files {
            if file.hidden && !state.show_extra { continue; }
            let path_matches = path.to_lowercase().contains(&needle);
            let mut matched = path_matches;
            if let Some(group) = file.group.and_then(|i| wiki.symbol_tree.get(i)) {
                for sym in &group.symbols {
                    if path_matches || sym.name.to_lowercase().contains(&needle)
                        || sym.qualified_name.to_lowercase().contains(&needle) {
                        matches.insert(sym.definition_id);
                        if let Some(owner) = sym.owner_id { matches.insert(owner); }
                        matched = true;
                    }
                }
            }
            if matched {
                dirs.insert(PathBuf::from(path));
                for (i, _) in path.match_indices('/') { dirs.insert(PathBuf::from(&path[..i])); }
            }
        }
    }
    let expanded = |node: &Node| if filtering { !state.folded_matches.contains(node) }
        else { state.expanded.contains(node) };
    let open = if filtering {
        dirs.iter().filter(|dir| expanded(&Node::Path(dir.to_string_lossy().into())))
            .cloned().collect()
    } else {
        state.expanded.iter().filter_map(|n| match n {
            Node::Path(path) => Some(PathBuf::from(path)), _ => None,
        }).collect()
    };
    let mut rows = Vec::new();
    for row in flatten_browse_tree(&data.entries_by_dir, &open) {
        let path = row.entry.path;
        let directory = row.entry.kind == BrowseEntryKind::Directory;
        if filtering && !dirs.contains(Path::new(&path)) { continue; }
        if directory && !state.show_extra && !data.default_dirs.contains(&path) { continue; }
        let file = data.files.get(&path);
        if file.is_some_and(|f| f.hidden && !state.show_extra) { continue; }
        let node = Node::Path(path.clone());
        let children = directory || file.is_some_and(|f| f.symbol_count > 0);
        let is_open = children && expanded(&node);
        rows.push(WikiLeftVirtualRow::Project(Row {
            node, directory, children, expanded: is_open, depth: row.depth, definition: None,
        }));
        if !is_open { continue; }
        let Some(group) = file.and_then(|f| f.group).and_then(|i| wiki.symbol_tree.get(i)) else { continue; };
        let included = |id: &i64| !filtering || matches.contains(id);
        for sym in &group.symbols {
            if sym.owner_id.is_some() || !included(&sym.definition_id) { continue; }
            let node = Node::Symbol(path.clone(), sym.qualified_name.clone());
            let members = data.members.get(&sym.definition_id).into_iter().flatten().filter(|id| included(id));
            let children = members.clone().next().is_some();
            let is_open = children && expanded(&node);
            rows.push(WikiLeftVirtualRow::Project(Row {
                node, directory: false, children, expanded: is_open, depth: row.depth + 1,
                definition: Some(sym.definition_id),
            }));
            if is_open {
                for &id in members {
                    if let Some((_, child)) = data.definition(&wiki.symbol_tree, id) {
                        rows.push(WikiLeftVirtualRow::Project(Row {
                            node: Node::Symbol(path.clone(), child.qualified_name.clone()),
                            directory: false, children: false, expanded: false, depth: row.depth + 2,
                            definition: Some(id),
                        }));
                    }
                }
            }
        }
    }
    rows
}

pub(super) fn row_at(rows: &[WikiLeftVirtualRow], index: usize) -> Option<&Row> {
    match rows.get(index)? { WikiLeftVirtualRow::Project(row) => Some(row), _ => None }
}

fn position(rows: &[WikiLeftVirtualRow], node: &Node) -> Option<usize> {
    rows.iter().position(|row| matches!(row, WikiLeftVirtualRow::Project(r) if &r.node == node))
}

#[derive(Debug, PartialEq)]
pub(super) enum TreeAction { Move(usize), Toggle, Open }

pub(super) fn key_action(rows: &[WikiLeftVirtualRow], index: usize, key: &str) -> Option<TreeAction> {
    let row = row_at(rows, index)?;
    let next = match key {
        "up" => index.saturating_sub(1),
        "down" => (index + 1).min(rows.len() - 1),
        "home" => 0,
        "end" => rows.len() - 1,
        "right" if row.expanded => (index + 1).min(rows.len() - 1),
        "left" if !row.expanded => (0..index).rev().find(|i| row_at(rows, *i).is_some_and(|r| r.depth < row.depth)).unwrap_or(index),
        "left" | "right" | "space" if row.children => return Some(TreeAction::Toggle),
        "enter" => return Some(TreeAction::Open),
        _ => return None,
    };
    Some(TreeAction::Move(next))
}

impl RepositoryView {
    pub(in crate::wiki_view) fn project_rows(&self) -> Arc<Vec<WikiLeftVirtualRow>> {
        Arc::clone(self.wiki.symbol_rows.get_or_init(|| Arc::new(visible_rows(&self.wiki, &self.wiki_project_filter.value))))
    }

    pub(crate) fn on_wiki_project_filter_changed(&mut self) {
        self.wiki.project.folded_matches.clear();
        self.wiki.project.cursor = None;
        self.wiki.symbol_rows.take();
        self.uniform_scroll_handle(SCROLL).scroll_to_item(0, ScrollStrategy::Top);
    }

    pub(in crate::wiki_view) fn reveal_project(&mut self, node: Node) {
        let mut ancestors: Vec<_> = node.path().match_indices('/').map(|(i, _)| Node::Path(node.path()[..i].into())).collect();
        if let Node::Symbol(path, qn) = &node {
            ancestors.push(Node::Path(path.clone()));
            if let Some(id) = self.wiki.project_definition(qn).and_then(|(_, s)| s.owner_id)
                && let Some((_, owner)) = self.wiki.project.data.definition(&self.wiki.symbol_tree, id) {
                ancestors.push(Node::Symbol(path.clone(), owner.qualified_name.clone()));
            }
        }
        let mut changed = false;
        for parent in ancestors {
            changed |= if self.wiki_project_filter.value.trim().is_empty() {
                self.wiki.project.expanded.insert(parent)
            } else { self.wiki.project.folded_matches.remove(&parent) };
        }
        if changed { self.wiki.symbol_rows.take(); }
        self.wiki.project.selection = Some(node.clone());
        if let Some(index) = position(&self.project_rows(), &node) {
            self.wiki.project.cursor = Some(node);
            self.uniform_scroll_handle(SCROLL).scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    fn clear_and_locate_project(&mut self) {
        self.wiki_project_filter.clear();
        self.on_wiki_project_filter_changed();
        if let Some(node) = self.wiki.project.selection.clone() {
            if self.wiki.project.data.files.get(node.path()).is_some_and(|f| f.hidden) {
                self.wiki.project.show_extra = true;
            }
            self.reveal_project(node);
        }
        self.save_wiki_project();
    }

    fn project_row_action(&mut self, row: &Row, toggle: bool, source: bool) {
        self.wiki.project.cursor = Some(row.node.clone());
        if toggle || row.directory {
            if !row.children { return; }
            let filtering = !self.wiki_project_filter.value.trim().is_empty();
            let state = &mut self.wiki.project;
            let set = if filtering { &mut state.folded_matches } else { &mut state.expanded };
            if !set.remove(&row.node) { set.insert(row.node.clone()); }
            self.wiki.symbol_rows.take();
            if !filtering { self.save_wiki_project(); }
            return;
        }
        match &row.node {
            Node::Path(path) if source => self.project_source(path),
            Node::Path(path) => self.wiki_open_file(path.clone(), true),
            Node::Symbol(_, qn) => self.wiki_open_symbol_lens(qn.clone(), true),
        }
    }

    fn project_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.wiki.project.focus.get() else { return; };
        if event.keystroke.modifiers.modified() || self.wiki.omni_open { return; }
        let key = event.keystroke.key.as_str();
        if self.wiki_project_filter.focus.is_focused(window) && matches!(key, "down" | "enter") {
            if self.kit_field_has_ime_composition(FieldId::WikiProjectFilter, window, cx) { return; }
            window.focus(focus, cx);
            self.wiki.project.cursor = row_at(&self.project_rows(), 0).map(|r| r.node.clone());
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if !focus.is_focused(window) { return; }
        let rows = self.project_rows();
        let index = self.wiki.project.cursor.as_ref().and_then(|n| position(&rows, n)).unwrap_or(0);
        match key_action(&rows, index, key) {
            Some(TreeAction::Move(next)) => {
                self.wiki.project.cursor = row_at(&rows, next).map(|r| r.node.clone());
                self.uniform_scroll_handle(SCROLL).scroll_to_item(next, ScrollStrategy::Nearest);
            }
            Some(action) => self.project_row_action(row_at(&rows, index).unwrap(), action == TreeAction::Toggle, false),
            None => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::wiki_view) fn render_project_controls(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tab = self.active_tab_id();
        let view = cx.weak_entity();
        let state = &self.wiki.project;
        let focus = state.focus.get_or_init(|| cx.focus_handle().tab_stop(true));
        let extra = state.show_extra;
        let filtering = !self.wiki_project_filter.value.trim().is_empty();
        let hidden = state.selection.as_ref().is_some_and(|node| {
            !state.data.visible(node.path(), extra) || (filtering && position(&self.project_rows(), node).is_none())
        });
        let menu = settings_content_button("wiki-project-options", text(msg::ACTIONS),
            if extra { SettingsButtonTone::SelectedTab } else { SettingsButtonTone::Quiet }, true, cx)
            .size(px(28.)).min_w(px(28.)).px_0().tooltip(text(msg::ACTIONS))
            .child(toolbar_icon_with_size(ToolbarIcon::ListTree, ui_theme::CONTENT_SECONDARY, 16., 16.))
            .dropdown_menu(move |menu, _, _| {
                let toggle = view.clone();
                let collapse = view.clone();
                let locate = view.clone();
                menu.item(PopupMenuItem::new(text(msg::SHOW_EXTRA)).checked(extra).on_click(move |_, _, app| {
                    let _ = toggle.update(app, |this, cx| {
                        if this.active_tab_id() != tab { return; }
                        this.wiki.project.show_extra = !extra;
                        this.wiki.invalidate_symbol_rows();
                        this.on_wiki_project_filter_changed();
                        if this.wiki.omni_open { this.on_wiki_search_changed(); }
                        cx.notify();
                    });
                })).item(PopupMenuItem::new(text(msg::COLLAPSE)).on_click(move |_, _, app| {
                    let _ = collapse.update(app, |this, cx| {
                        if this.active_tab_id() != tab { return; }
                        if filtering {
                            this.wiki.project.folded_matches = this.project_rows().iter().filter_map(|r| {
                                if let WikiLeftVirtualRow::Project(row) = r && row.children { Some(row.node.clone()) } else { None }
                            }).collect();
                        } else { this.wiki.project.expanded.clear(); }
                        this.wiki.symbol_rows.take();
                        this.wiki.project.cursor = None;
                        this.save_wiki_project();
                        cx.notify();
                    });
                })).item(PopupMenuItem::new(text(if hidden || filtering { msg::CLEAR_LOCATE } else { msg::LOCATE }))
                    .on_click(move |_, _, app| {
                        let _ = locate.update(app, |this, cx| {
                            if this.active_tab_id() != tab { return; }
                            this.clear_and_locate_project();
                            cx.notify();
                        });
                    }))
            });
        div().flex().flex_col().gap_1().min_w(px(0.)).track_focus(focus).on_key_down(cx.listener(Self::project_key))
            .child(div().flex().items_center().gap_1().child(div().flex_1().min_w(px(0.))
                .child(self.input(FieldId::WikiProjectFilter, true, window, cx))).child(menu))
            .when(hidden, |bar| bar.child(settings_command_button("wiki-project-reveal", text(msg::CLEAR_LOCATE),
                SettingsButtonTone::Secondary, true, cx).tooltip(text(msg::HIDDEN))
                .on_click(cx.listener(|this, _, _, cx| { this.clear_and_locate_project(); cx.notify(); }))))
            .into_any_element()
    }

    pub(in crate::wiki_view) fn render_project_row(&self, row: &Row, first: bool, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let state = &self.wiki.project;
        let selected = state.selection.as_ref() == Some(&row.node);
        let focused = state.focus.get().is_some_and(|h| h.is_focused(window))
            && state.cursor.as_ref().map_or(first, |n| n == &row.node);
        let tab = self.active_tab_id();
        let oid = self.wiki.head_commit_oid.clone();
        let id = format!("wiki-project-{tab:?}-{oid}-{:?}", row.node);
        let path = row.node.path().to_owned();
        let sym = row.definition.and_then(|id| state.data.definition(&self.wiki.symbol_tree, id)).map(|(_, s)| s);
        let name = sym.map(|s| s.name.as_str()).unwrap_or_else(|| path.rsplit('/').next().unwrap_or(&path));
        let caption = sym.map(|s| ui_i18n::format(msg::MATCH, &[("name", &s.qualified_name), ("path", &path),
            ("line", &s.start_line.to_string())])).unwrap_or_else(|| path.clone());
        let tip = ui_i18n::format(if row.expanded { msg::FOLD } else { msg::UNFOLD }, &[("name", name)]);
        let arrow = row.clone();
        let open = row.clone();
        let arrow_oid = oid.clone();
        let open_oid = oid.clone();
        let line = list_row_surface(id.clone(), selected).flex().items_center().w_full().min_w(px(0.)).h(px(30.))
            .pl(px(browse_tree_indent(row.depth).min(100.))).pr_1()
            .when(focused, |line| line.border_1().border_color(rgb(ui_theme::PRIMARY)))
            .child(div().w(px(20.)).flex_none().when(row.children, |slot| slot.child(
                Button::new(format!("{id}-toggle")).focusable(false).size(px(20.)).flex().items_center().justify_center()
                    .accessibility_label(tip.clone()).tooltip(move |_, cx| tooltip_text(tip.clone(), cx))
                    .cursor_pointer().rounded(px(ui_theme::RADIUS_XS)).hover(|s| s.bg(rgb(ui_theme::STATE_HOVER)))
                    .child(toolbar_icon_rotated(ToolbarIcon::ChevronRight, ui_theme::CONTENT_SECONDARY, if row.expanded { 90. } else { 0. }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.active_tab_id() != tab || this.wiki.head_commit_oid != arrow_oid { return; }
                        if let Some(focus) = this.wiki.project.focus.get() { window.focus(focus, cx); }
                        this.project_row_action(&arrow, true, false);
                        cx.notify();
                    })))))
            .child(Button::new(format!("{id}-title")).focusable(false).flex().flex_1().min_w(px(0.)).h_full()
                .items_center().gap_1().cursor_pointer().active(|s| s.opacity(0.8))
                .accessibility_label(caption.clone()).tooltip(move |_, cx| tooltip_text(caption.clone(), cx))
                .when_some(sym, |title, sym| {
                    let (bg, fg) = symbol_kind_colors(&sym.label);
                    title.child(div().flex_none().px_1().rounded(px(ui_theme::RADIUS_XS)).bg(rgb(bg))
                        .text_color(rgb(fg)).text_size(px(ui_theme::TYPE_META)).child(short_symbol_label(&sym.label)))
                })
                .child(div().flex_1().min_w(px(0.)).whitespace_nowrap().overflow_hidden()
                    .text_size(px(ui_theme::TYPE_BODY)).text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .when(selected || row.directory, |s| s.font_weight(FontWeight::SEMIBOLD)).child(name.to_owned()))
                .when(sym.is_some_and(|s| s.has_ai_note), |title| title.child(toolbar_icon_with_size(ToolbarIcon::Ai, ui_theme::PRIMARY, 12., 12.)))
                .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    if this.active_tab_id() != tab || this.wiki.head_commit_oid != open_oid { return; }
                    if let Some(focus) = this.wiki.project.focus.get() { window.focus(focus, cx); }
                    this.project_row_action(&open, false, event.click_count() == 2);
                    cx.notify();
                })));
        if row.directory || sym.is_some() { return line.into_any_element(); }
        let view = cx.weak_entity();
        let source = !state.data.files[&path].submodule;
        line.context_menu(move |menu, _, _| {
            let mut menu = menu;
            for label in [msg::SOURCE, msg::EXPLAIN_FILE, msg::LOCATE_KNOWLEDGE, msg::COPY] {
                if (label.key == msg::SOURCE.key || label.key == msg::EXPLAIN_FILE.key) && !source { continue; }
                let view = view.clone();
                let oid = oid.clone();
                let path = path.clone();
                menu = menu.item(PopupMenuItem::new(text(label)).on_click(move |_, _, app| {
                    let _ = view.update(app, |this, cx| {
                        if this.active_tab_id() != tab || this.wiki.head_commit_oid != oid
                            || !this.wiki.project.data.files.contains_key(&path) { return; }
                        if label.key == msg::SOURCE.key { this.project_source(&path); }
                        else if label.key == msg::EXPLAIN_FILE.key { this.wiki_explain_file(&path); }
                        else if label.key == msg::COPY.key {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
                            this.status = ui_i18n::encode(msg::COPIED, &[]);
                        } else {
                            let related = this.wiki.project.data.related_pages(&path, None);
                            if let [slug] = related.as_slice() { this.wiki_open_module_page((*slug).to_owned(), true); }
                            else { this.wiki_open_file(path.clone(), true); }
                        }
                        cx.notify();
                    });
                }));
            }
            menu
        }).into_any_element()
    }
}

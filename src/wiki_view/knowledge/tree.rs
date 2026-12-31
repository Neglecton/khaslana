use super::*;
use gpui::{Div, SharedString};
use gpui_kit::base::Button;
use gpui_kit::component::menu::ContextMenuExt as _;

const UNLISTED: &str = "unlisted";
const SCROLL: &str = "wiki-left-scroll";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Stale,
    Changed,
    Review,
}

impl Filter {
    fn label(self) -> &'static str {
        text(match self {
            Self::All => messages::FILTER_ALL,
            Self::Stale => msg::STALE,
            Self::Changed => msg::CHANGED,
            Self::Review => msg::REVIEW,
        })
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct TreeState {
    revision: Option<u64>,
    generation: (u64, u64, u64, usize, usize),
    expanded: HashSet<String>,
    restored: bool,
    // 筛选时默认展开所有命中祖先，手动收起仅在本次筛选中有效。
    folded_matches: HashSet<String>,
    filter: Filter,
    selected: Option<String>,
    cursor: Option<String>,
    focus: Option<FocusHandle>,
    focused: bool,
    rows: OnceCell<Vec<KnowledgeRow>>,
}

#[derive(Clone, Debug)]
pub(crate) struct KnowledgeRow {
    id: SharedString,
    title: SharedString,
    slug: Option<SharedString>,
    page: Option<usize>,
    pub(super) depth: usize,
    children: bool,
    pub(super) expanded: bool,
    pub(super) total: usize,
    pub(super) stale: usize,
}

impl KnowledgeRow {
    fn name(&self) -> SharedString {
        if self.id.as_ref() == UNLISTED { text(msg::UNLISTED).into() } else { self.title.clone() }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct KnowledgeHistory {
    expanded: Vec<String>,
    query: String,
    filter: Filter,
    stale_only: bool,
    folded: HashSet<String>,
    selected: Option<String>,
    cursor: Option<String>,
}

impl KnowledgeState {
    pub(crate) fn history(&self, stale_only: bool) -> KnowledgeHistory {
        KnowledgeHistory {
            expanded: self.expanded_ids(),
            query: self.filter.as_ref().map(|f| f.truth.value.clone()).unwrap_or_default(),
            filter: self.tree.filter, stale_only, folded: self.tree.folded_matches.clone(),
            selected: self.tree.selected.clone(), cursor: self.tree.cursor.clone(),
        }
    }

    pub(crate) fn restore_history(&mut self, history: KnowledgeHistory) -> bool {
        self.restore_expanded(history.expanded);
        if let Some(field) = &mut self.filter && field.truth.value != history.query {
            field.truth.set_value(history.query);
        }
        self.tree.filter = history.filter;
        self.tree.folded_matches = history.folded;
        self.tree.selected = history.selected;
        self.tree.cursor = history.cursor;
        history.stale_only
    }

    pub(crate) fn expanded_ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.tree.expanded.iter().cloned().collect();
        ids.sort_unstable();
        ids
    }

    pub(crate) fn restore_expanded(&mut self, ids: Vec<String>) {
        self.tree.expanded = ids.into_iter().collect();
        self.tree.restored = true;
        self.tree.rows.take();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SplitOrigin {
    tab: RepoTabId,
    revision: u64,
    node_id: String,
}

impl SplitOrigin {
    pub(super) fn for_page(view: &RepositoryView, slug: &str) -> Option<Self> {
        Some(Self {
            tab: view.active_tab_id()?, revision: view.wiki.catalog.revision,
            node_id: view.wiki.split_node(slug)?.id.clone(),
        })
    }

    pub(super) fn matches(&self, view: &RepositoryView, slug: &str) -> bool {
        view.active_tab_id() == Some(self.tab) && view.wiki.catalog.revision == self.revision
            && view.wiki.split_node(slug).is_some_and(|node| node.id == self.node_id)
    }
}

impl WikiTabState {
    pub(super) fn split_node(&self, slug: &str) -> Option<&khaslana::wiki::catalog::CatalogNode> {
        // 筛选会隐藏未命中的子项，是否为叶子须从正式目录判断，不能依赖可见行的箭头。
        if slug == "overview" || matches!(self.catalog.specs.get(slug)?.template.as_str(), "overview" | "file" | "symbol")
            || !self.pages.iter().any(|page| page.slug == slug && page.kind == WikiPageKind::Module)
        { return None; }
        let node = self.catalog.nodes.iter().find(|node| node.slug.as_deref() == Some(slug))?;
        (!self.catalog.nodes.iter().any(|child| child.parent.as_ref() == Some(&node.id))).then_some(node)
    }

    fn knowledge_filter(&self) -> Filter {
        if self.filter_stale_only { Filter::Stale } else { self.knowledge.tree.filter }
    }

    fn query(&self) -> &str {
        self.knowledge.filter.as_ref().map_or("", |f| f.truth.value.trim())
    }

    fn filtering(&self) -> bool {
        !self.query().is_empty() || self.knowledge_filter() != Filter::All
    }

    fn visible_knowledge(&self) -> &[KnowledgeRow] {
        self.knowledge.tree.rows.get_or_init(|| flatten(self, self.query(), self.knowledge_filter()))
    }
}

/// 目录服务提供经过校验的前序。先向上汇总命中状态，再按展开集合跳过不可见子树。
/// 旧库可能有很深的父链，全程不递归，也不为每个分组复制一份后代集合。
pub(super) fn flatten(wiki: &WikiTabState, query: &str, filter: Filter) -> Vec<KnowledgeRow> {
    let catalog = &wiki.catalog;
    let pages: HashMap<_, _> = wiki.pages.iter().enumerate()
        .map(|(index, page)| (page.slug.as_str(), index)).collect();
    let mut seen = HashSet::new();
    let mut rows = Vec::with_capacity(catalog.nodes.len());
    let page_id = |slug: &str| catalog.page_ids.get(slug).map_or_else(
        || format!("slug:{slug}"), |id| format!("page:{id}"));
    let push = |rows: &mut Vec<KnowledgeRow>, depth, id: String, title: &str, slug: Option<&str>| {
        let page = slug.and_then(|s| pages.get(s)).copied();
        let stale = slug.and_then(|s| wiki.staleness.get(s)).is_some_and(PageStaleness::is_actionable_stale);
        rows.push(KnowledgeRow {
            id: id.into(), depth, title: title.to_owned().into(), slug: slug.map(|s| s.to_owned().into()),
            page, children: false, expanded: false, total: usize::from(slug.is_some()), stale: usize::from(stale),
        });
    };
    for (depth, node) in catalog.depth_first().unwrap_or_default() {
        let slug = node.slug.as_deref().filter(|s| seen.insert(page_id(s)));
        push(&mut rows, depth, format!("node:{}", node.id), &node.title, slug);
    }
    // 隐藏总览只移除入口，不把它作为移出的历史页再挂回来。
    let mut added_group = false;
    for page in &wiki.pages {
        let id = page_id(&page.slug);
        if page.kind == WikiPageKind::Overview || !seen.insert(id.clone()) { continue; }
        if !added_group {
            push(&mut rows, 0, UNLISTED.into(), "", None);
            added_group = true;
        }
        push(&mut rows, 1, id, &page.title, Some(&page.slug));
    }

    let query = query.trim().to_lowercase();
    let filtering = !query.is_empty() || filter != Filter::All;
    let mut ancestors: Vec<usize> = Vec::new();
    let mut matches = vec![false; rows.len()];
    let mut parent = vec![None; rows.len()];
    let mut matched_group = None;
    for (i, row) in rows.iter().enumerate() {
        ancestors.truncate(row.depth);
        parent[i] = ancestors.last().copied();
        ancestors.push(i);
        if matched_group.is_some_and(|depth| depth >= row.depth) { matched_group = None; }
        let found = query.is_empty() || matched_group.is_some()
            || row.name().to_lowercase().contains(&query)
            || row.slug.as_ref().is_some_and(|s| s.to_lowercase().contains(&query))
            || row.page.is_some_and(|p| wiki.pages[p].title.to_lowercase().contains(&query));
        if found && row.slug.is_none() && matched_group.is_none() { matched_group = Some(row.depth); }
        matches[i] = found && match filter {
            Filter::All => true,
            Filter::Stale => row.stale > 0,
            Filter::Changed => row.slug.as_ref().is_some_and(|s| catalog.changed_specs.contains(s.as_ref())),
            Filter::Review => row.slug.as_ref().is_some_and(|s| catalog.review_required.contains(s.as_ref())),
        };
    }
    for i in (0..rows.len()).rev() {
        let Some(p) = parent[i] else { continue };
        rows[p].total += rows[i].total;
        rows[p].stale += rows[i].stale;
        if matches[i] && rows[i].total > 0 {
            matches[p] = true;
            rows[p].children = true;
        }
    }
    let tree = &wiki.knowledge.tree;
    let mut visible_depth = 0;
    let mut output = Vec::new();
    for (mut row, included) in rows.into_iter().zip(matches) {
        if !included || row.total == 0 || row.depth > visible_depth { continue; }
        row.expanded = row.children && if filtering {
            !tree.folded_matches.contains(row.id.as_ref())
        } else {
            tree.expanded.contains(row.id.as_ref())
        };
        visible_depth = row.depth + usize::from(row.expanded);
        output.push(row);
    }
    output
}

impl RepositoryView {
    pub(super) fn sync_knowledge_tree(&mut self, window: &Window, cx: &mut Context<Self>) {
        let wiki = &mut self.wiki;
        let tree = &mut wiki.knowledge.tree;
        let focus = tree.focus.get_or_insert_with(|| cx.focus_handle().tab_stop(true));
        tree.focused = focus.is_focused(window);
        let changed = tree.revision != Some(wiki.catalog.revision);
        let generation = (wiki.catalog.data_version, wiki.load_generation, wiki.staleness_generation,
            wiki.catalog.nodes.len(), wiki.pages.len());
        if changed || generation != tree.generation {
            tree.rows.take();
            tree.generation = generation;
        }
        // 尚未规划的空库不算首次展开，否则初次应用目录后所有根节点都会被折叠。
        if changed && wiki.loaded && !wiki.catalog.nodes.is_empty() {
            let roots = wiki.catalog.nodes.iter().filter(|node| node.parent.is_none())
                .map(|node| format!("node:{}", node.id));
            if tree.revision.is_none() && !tree.restored { tree.expanded.extend(roots); }
            let valid: HashSet<_> = wiki.catalog.nodes.iter().map(|n| format!("node:{}", n.id)).collect();
            tree.expanded.retain(|id| id == UNLISTED || valid.contains(id));
            tree.revision = Some(wiki.catalog.revision);
            self.reveal_knowledge_page();
        }
    }

    pub(in crate::wiki_view) fn knowledge_rows(&self) -> Vec<WikiLeftVirtualRow> {
        self.wiki.visible_knowledge().iter().cloned().map(WikiLeftVirtualRow::Knowledge).collect()
    }

    pub(in crate::wiki_view) fn reveal_wiki_split(&mut self, slug: &str) {
        let Some(node) = self.wiki.catalog.nodes.iter().find(|node| node.slug.as_deref() == Some(slug)) else { return };
        let id = format!("node:{}", node.id);
        if let Some(field) = &mut self.wiki.knowledge.filter { field.truth.set_value(String::new()); }
        self.set_filter(Filter::All);
        self.wiki.knowledge.tree.expanded.insert(id);
        // 复用正文导航来展开祖先、定位光标、切换窄窗页签并保存展开状态。
        self.wiki_open_module_page(slug.to_owned(), false);
    }

    pub(crate) fn reveal_knowledge_page(&mut self) {
        let WikiActiveView::Module(slug) = &self.wiki.active_view else { return };
        let slug = slug.clone();
        self.wiki.knowledge.tree.selected = Some(slug.clone());
        self.locate_knowledge(&slug);
    }

    fn locate_knowledge(&mut self, slug: &str) {
        let wiki = &mut self.wiki;
        let filtered = wiki.filtering();
        let tree = &mut wiki.knowledge.tree;
        let mut chain = Vec::new();
        for (depth, node) in wiki.catalog.depth_first().unwrap_or_default() {
            chain.truncate(depth);
            if node.slug.as_deref() == Some(slug) { break; }
            chain.push(format!("node:{}", node.id));
        }
        if !wiki.catalog.nodes.iter().any(|node| node.slug.as_deref() == Some(slug)) {
            chain.clear();
            if slug != "overview" { chain.push(UNLISTED.to_owned()); }
        }
        for id in chain {
            tree.folded_matches.remove(&id);
            if !filtered { tree.expanded.insert(id); }
        }
        tree.rows.take();
        if let Some((index, row)) = wiki.visible_knowledge().iter().enumerate()
            .find(|(_, row)| row.slug.as_deref() == Some(slug)) {
            wiki.knowledge.tree.cursor = Some(row.id.to_string());
            self.uniform_scroll_handle(SCROLL).scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    pub(super) fn filter_changed(&mut self) {
        let tree = &mut self.wiki.knowledge.tree;
        tree.rows.take();
        tree.folded_matches.clear();
        tree.cursor = None;
        self.uniform_scroll_handle(SCROLL).scroll_to_item(0, ScrollStrategy::Nearest);
    }

    pub(in crate::wiki_view) fn knowledge_is_filtering(&self) -> bool {
        self.wiki.filtering()
    }

    pub(in crate::wiki_view) fn clear_knowledge_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_knowledge_query(window, cx);
        self.set_filter(Filter::All);
    }

    fn set_filter(&mut self, filter: Filter) {
        self.wiki.filter_stale_only = filter == Filter::Stale;
        self.wiki.knowledge.tree.filter = if self.wiki.filter_stale_only { Filter::All } else { filter };
        self.filter_changed();
    }

    fn collapse_knowledge(&mut self) {
        let wiki = &mut self.wiki;
        let filtered = wiki.filtering();
        let tree = &mut wiki.knowledge.tree;
        if filtered {
            tree.folded_matches.extend(wiki.catalog.nodes.iter().map(|n| format!("node:{}", n.id)));
            tree.folded_matches.insert(UNLISTED.into());
        } else {
            tree.expanded.clear();
        }
        tree.rows.take();
        tree.cursor = None;
        self.uniform_scroll_handle(SCROLL).scroll_to_item(0, ScrollStrategy::Nearest);
        if !filtered { self.save_wiki_project(); }
    }

    fn activate_knowledge(&mut self, row: &KnowledgeRow, arrow: bool, window: &mut Window, cx: &mut Context<Self>) {
        let filtered = self.wiki.filtering();
        let tree = &mut self.wiki.knowledge.tree;
        tree.cursor = Some(row.id.to_string());
        if let Some(focus) = &tree.focus { window.focus(focus, cx); }
        if !arrow && let Some(slug) = &row.slug {
            self.wiki_open_module_page(slug.to_string(), true);
        } else if row.children {
            let set = if filtered { &mut tree.folded_matches } else { &mut tree.expanded };
            if row.expanded == filtered { set.insert(row.id.to_string()); } else { set.remove(row.id.as_ref()); }
            tree.rows.take();
            if !filtered { self.save_wiki_project(); }
        }
        cx.notify();
    }

    pub(super) fn focus_knowledge_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.wiki.visible_knowledge().first() {
            self.wiki.knowledge.tree.cursor = Some(row.id.to_string());
            if let Some(focus) = &self.wiki.knowledge.tree.focus { window.focus(focus, cx); }
            self.uniform_scroll_handle(SCROLL).scroll_to_item(0, ScrollStrategy::Nearest);
        }
    }

    fn knowledge_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let tree = &self.wiki.knowledge.tree;
        if !tree.focus.as_ref().is_some_and(|focus| focus.is_focused(window))
            || event.keystroke.modifiers.modified() { return; }
        let rows = self.wiki.visible_knowledge();
        if rows.is_empty() { return; }
        let index = rows.iter().position(|r| Some(r.id.as_ref()) == tree.cursor.as_deref()).unwrap_or(0);
        let row = &rows[index];
        let key = event.keystroke.key.as_str();
        let target = match key {
            "up" => Some(index.saturating_sub(1)),
            "down" => Some((index + 1).min(rows.len() - 1)),
            "home" => Some(0),
            "end" => Some(rows.len() - 1),
            "right" if row.expanded => Some((index + 1).min(rows.len() - 1)),
            "left" if !row.expanded => Some(rows[..index].iter().rposition(|r| r.depth < row.depth).unwrap_or(index)),
            "left" | "right" | "space" | "enter" => None,
            _ => return,
        };
        if let Some(next) = target {
            self.wiki.knowledge.tree.cursor = Some(rows[next].id.to_string());
            self.uniform_scroll_handle(SCROLL).scroll_to_item(next, ScrollStrategy::Nearest);
        } else {
            self.activate_knowledge(&row.clone(), key != "enter", window, cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(in crate::wiki_view) fn render_knowledge_controls(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = self.active_tab_id();
        let view = cx.weak_entity();
        let filter = self.wiki.knowledge_filter();
        let filtered = self.wiki.filtering();
        let filter_menu = settings_content_button("wiki-tree-actions", text(msg::FILTER_ACTIONS),
            if filtered { SettingsButtonTone::SelectedTab } else { SettingsButtonTone::Quiet }, true, cx)
            .size(px(28.0)).min_w(px(28.0)).px_0().tooltip(text(msg::FILTER_ACTIONS))
            .child(toolbar_icon_with_size(ToolbarIcon::ListTree, ui_theme::CONTENT_SECONDARY, 16.0, 16.0))
            .dropdown_menu(move |mut menu, _, _| {
                for choice in [Filter::All, Filter::Stale, Filter::Changed, Filter::Review] {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(choice.label()).checked(filter == choice)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.active_tab_id() != tab { return; }
                                this.set_filter(choice);
                                cx.notify();
                            });
                        }));
                }
                let collapse = view.clone();
                let locate = view.clone();
                menu.separator()
                    .item(PopupMenuItem::new(text(msg::COLLAPSE)).on_click(move |_, _, cx| {
                        let _ = collapse.update(cx, |this, cx| {
                            if this.active_tab_id() != tab { return; }
                            this.collapse_knowledge();
                            cx.notify();
                        });
                    }))
                    .item(PopupMenuItem::new(text(if filtered { msg::CLEAR_LOCATE } else { msg::LOCATE }))
                        .on_click(move |_, window, cx| {
                            let _ = locate.update(cx, |this, cx| {
                                if this.active_tab_id() != tab { return; }
                                this.clear_knowledge_query(window, cx);
                                this.set_filter(Filter::All);
                                if let Some(slug) = this.wiki.knowledge.tree.selected.clone() {
                                    this.locate_knowledge(&slug);
                                }
                                cx.notify();
                            });
                        }))
            });
        div().flex().flex_col().gap_1().min_w(px(0.0))
            .child(div().flex().items_center().gap_1()
                .child(div().flex_1().min_w(px(0.0)).child(self.knowledge_strategy_menu(false, cx)))
                .child(icon_button("wiki-plan-open".into(), ToolbarIcon::Wrench, text(msg::SETTINGS), true)
                    .size(px(28.0)).on_click(cx.listener(|this, _, _, cx| { this.open_plan_settings(); cx.notify(); }))))
            .child(div().flex().items_center().gap_1()
                .child(div().flex_1().min_w(px(0.0)).child(self.render_knowledge_filter(cx)))
                .child(filter_menu))
            .when(filter != Filter::All, |bar| bar.child(settings_content_button("wiki-clear-status",
                text(msg::CLEAR_STATUS), SettingsButtonTone::SelectedTab, true, cx)
                .w_full().min_w(px(0.0)).px_1().h(px(24.0)).tooltip(text(msg::CLEAR_STATUS))
                .child(div().text_size(px(ui_theme::TYPE_META)).child(filter.label()))
                .child(toolbar_icon_with_size(ToolbarIcon::Close, ui_theme::PRIMARY, 12.0, 14.0))
                .on_click(cx.listener(|this, _, _, cx| { this.set_filter(Filter::All); cx.notify(); }))))
            // 虚拟行随滚动卸载，键盘焦点固定在与列表同寿命的头部，行内只画焦点提示。
            .when_some(self.wiki.knowledge.tree.focus.as_ref(), |bar, focus| bar.track_focus(focus))
            .on_key_down(cx.listener(Self::knowledge_key))
    }

    pub(in crate::wiki_view) fn wiki_split_button(&self, page: &WikiPageRecord, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !matches!(page.status, WikiPageStatus::Pending | WikiPageStatus::Failed) { return None; }
        let origin = SplitOrigin::for_page(self, &page.slug)?;
        let disabled = self.split_disabled_reason();
        let slug = page.slug.clone();
        Some(settings_command_button(format!("wiki-page-split-{slug}"), text(msg::SPLIT),
            SettingsButtonTone::Secondary, disabled.is_none(), cx)
            .h(px(30.0)).tooltip(text(disabled.unwrap_or(msg::SPLIT_HINT)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if matches!(&this.wiki.active_view, WikiActiveView::Module(active) if active == &slug) {
                    this.open_wiki_split(&origin, &slug);
                    cx.notify();
                }
            })).into_any_element())
    }

    pub(in crate::wiki_view) fn render_knowledge_row(&self, row: &KnowledgeRow, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tree = &self.wiki.knowledge.tree;
        let rows = self.wiki.visible_knowledge();
        let cursor = tree.cursor.as_deref().or_else(|| rows.first().map(|r| r.id.as_ref()));
        let focused = tree.focused && cursor == Some(row.id.as_ref());
        let selected = row.slug.is_some() && row.slug.as_deref() == tree.selected.as_deref();
        let tab = self.active_tab_id();
        let id = format!("wiki-knowledge-{tab:?}-{}", row.id);
        let arrow = row.clone();
        let open = row.clone();
        let name = row.name();
        let mut caption = name.to_string();
        let mut flags = div().flex().flex_none().gap_1().items_center();
        if let Some(page) = row.page.and_then(|i| self.wiki.pages.get(i)) {
            let running = self.wiki_body_job(WikiJobKind::Pages, &page.slug).is_some();
            let (label, _, fg) = wiki_page_status_badge(page.status, running, &PageStaleness::Fresh);
            let label = if !running && page.status == WikiPageStatus::Ready { text(msg::READY) } else { label };
            flags = flags.child(div().size(px(7.0)).rounded_full().bg(rgb(if page.status == WikiPageStatus::Ready && !running {
                ui_theme::FEEDBACK_SUCCESS_TEXT
            } else if page.status == WikiPageStatus::Generating || running { ui_theme::PRIMARY } else { fg })));
            caption.push_str(&format!(" · {label}"));
            if let Some(stale) = self.wiki.staleness.get(&page.slug).filter(|st| st.is_actionable_stale()) {
                let (label, _, _) = wiki_page_status_badge(WikiPageStatus::Ready, false, stale);
                caption.push_str(&format!(" · {label}"));
                flags = flags.child(marker("!"));
            }
            if self.wiki.catalog.changed_specs.contains(&page.slug) {
                caption.push_str(&format!(" · {}", text(msg::CHANGED)));
                flags = flags.child(marker("Δ"));
            }
            if self.wiki.catalog.review_required.contains(&page.slug) {
                caption.push_str(&format!(" · {}", text(msg::REVIEW)));
                flags = flags.child(marker("?"));
            }
        } else {
            let count = ui_i18n::format(msg::GROUP_COUNT, &[("total", &row.total.to_string()), ("stale", &row.stale.to_string())]);
            caption.push_str(&format!(" · {count}"));
            flags = if row.stale > 0 {
                flags.child(pill_badge(format!("{}/{}", row.stale, row.total), ui_theme::FEEDBACK_WARNING_BG, ui_theme::FEEDBACK_WARNING_TEXT))
            } else {
                flags.child(div().text_size(px(ui_theme::TYPE_META)).text_color(rgb(ui_theme::CONTENT_TERTIARY)).child(row.total.to_string()))
            };
        }
        let toggle = ui_i18n::format(if row.expanded { msg::FOLD } else { msg::UNFOLD }, &[("name", &name)]);
        let subtree = row.id.strip_prefix("node:").map(str::to_owned);
        let split_slug = row.slug.clone();
        let view = cx.weak_entity();
        let revision = self.wiki.catalog.revision;
        list_row_surface(id.clone(), selected).flex().items_center().w_full().h(px(30.0)).min_w(px(0.0))
            .pl(px(browse_tree_indent(row.depth.min(MAX_DEPTH)))).pr_1()
            .when(focused, |line| line.border_1().border_color(rgb(ui_theme::PRIMARY)))
            .child(div().flex_none().w(px(20.0)).when(row.children, |slot| slot.child(
                Button::new(format!("{id}-toggle")).focusable(false).size(px(20.0)).flex().items_center().justify_center()
                    .accessibility_label(toggle.clone()).tooltip(move |_, cx| tooltip_text(toggle.clone(), cx))
                    .cursor_pointer().rounded(px(ui_theme::RADIUS_XS)).hover(|s| s.bg(rgb(ui_theme::STATE_HOVER)))
                    .child(toolbar_icon_rotated(ToolbarIcon::ChevronRight, ui_theme::CONTENT_SECONDARY, if row.expanded { 90.0 } else { 0.0 }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.active_tab_id() == tab { this.activate_knowledge(&arrow, true, window, cx); }
                    })))))
            .child(Button::new(format!("{id}-title")).focusable(false).flex().flex_1().min_w(px(0.0)).h_full()
                .items_center().gap_1().cursor_pointer().active(|s| s.opacity(0.8))
                .accessibility_label(caption.clone()).tooltip(move |_, cx| tooltip_text(caption.clone(), cx))
                .child(div().flex_1().min_w(px(0.0)).whitespace_nowrap().overflow_hidden()
                    .text_size(px(ui_theme::TYPE_BODY)).text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .when(selected || row.slug.is_none(), |title| title.font_weight(FontWeight::SEMIBOLD)).child(name))
                .child(flags)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.active_tab_id() == tab { this.activate_knowledge(&open, false, window, cx); }
                })))
            .context_menu(move |mut menu, _, app| {
                if let Some(id) = &subtree {
                    // 仅在弹出菜单时查正式节点，不在渲染每个虚拟行时扫描目录。
                    if let (Some(tab), Some(slug), Some(entity)) = (tab, &split_slug, view.upgrade()) {
                        let this = entity.read(app);
                        let origin = SplitOrigin { tab, revision, node_id: id.clone() };
                        if origin.matches(this, slug) {
                            let disabled = this.split_disabled_reason();
                            let view = view.clone();
                            let slug = slug.clone();
                            menu = menu.item(PopupMenuItem::new(text(msg::SPLIT)).disabled(disabled.is_some())
                                .on_click(move |_, _, app| {
                                    let _ = view.update(app, |this, cx| {
                                        this.open_wiki_split(&origin, &slug);
                                        cx.notify();
                                    });
                                }));
                            if let Some(reason) = disabled { menu = menu.label(text(reason)); }
                            menu = menu.separator();
                        }
                    }
                    for (stale_only, label) in [(false, msg::GENERATE_BRANCH), (true, msg::UPDATE_BRANCH)] {
                        let view = view.clone();
                        let id = id.clone();
                        menu = menu.item(PopupMenuItem::new(text(label)).on_click(move |_, _, app| {
                            let _ = view.update(app, |this, cx| {
                                if this.active_tab_id() != tab || this.wiki.catalog.revision != revision { return; }
                                this.confirm_wiki_batch(stale_only, Some(&id));
                                cx.notify();
                            });
                        }));
                    }
                }
                menu
            })
    }
}

fn marker(label: &'static str) -> Div {
    div().flex_none().text_size(px(ui_theme::TYPE_META)).font_weight(FontWeight::BOLD)
        .text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT)).child(label)
}

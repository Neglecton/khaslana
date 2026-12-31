//! 工程目录独立保存焦点、选中和折叠状态。目录定位只读已经加载的提交快照。

use super::*;
use gpui::{FocusHandle, ScrollStrategy};
use gpui_kit::base::Button;
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem};
use khaslana::types::BrowseEntryKind;
use khaslana::ui_i18n::{self, text};
use khaslana::wiki::project_tree::{ProjectTree, definition_at_line, preferences_key};
use crate::browse_view::{browse_tree_indent, flatten_browse_tree};
use crate::ui::components::list_row_surface;

#[path = "../ui_resources/wiki_project_messages.rs"]
pub(super) mod msg;
mod overview;
mod tree;

pub(super) const SCROLL: &str = "wiki-project-scroll";

#[derive(Clone, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
pub(super) enum Node {
    Path(String),
    Symbol(String, String),
}

impl Node {
    fn path(&self) -> &str {
        match self { Self::Path(path) | Self::Symbol(path, _) => path }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Row {
    node: Node,
    depth: usize,
    directory: bool,
    children: bool,
    expanded: bool,
    definition: Option<i64>,
}

#[derive(Clone, Default, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Preferences {
    project_tab: bool,
    knowledge: Option<Vec<String>>,
    expanded: HashSet<Node>,
    selection: Option<Node>,
    page: Option<String>,
    active: Option<Node>,
    commit: String,
}

#[derive(Clone, Default, Debug)]
pub(crate) struct ProjectState {
    pub(crate) data: Arc<ProjectTree>,
    pub(crate) show_extra: bool,
    expanded: HashSet<Node>,
    folded_matches: HashSet<Node>,
    selection: Option<Node>,
    cursor: Option<Node>,
    focus: std::cell::OnceCell<FocusHandle>,
    selected_page: Option<String>,
    limits: HashMap<&'static str, usize>,
    pending_scroll: Option<gpui::Point<gpui::Pixels>>,
    save_counter: Arc<std::sync::atomic::AtomicU64>,
    save_lock: Arc<Mutex<()>>,
}

#[derive(Clone, Debug)]
pub(crate) struct History {
    target: WikiActiveView,
    commit: String,
    tab: WikiLeftTab,
    knowledge: knowledge::KnowledgeHistory,
    selection: Option<Node>,
    page: Option<String>,
    body: gpui::Point<gpui::Pixels>,
    document: Option<reader::Position>,
    left: gpui::Point<gpui::Pixels>,
    project: gpui::Point<gpui::Pixels>,
    expanded: HashSet<Node>,
    query: String,
    folded: HashSet<Node>,
    show_extra: bool,
}

impl WikiTabState {
    fn project_definition(&self, qn: &str) -> Option<(&str, &khaslana::wiki::symbol_lens::FileSymbolLeaf)> {
        let [id] = self.project.data.candidates(qn) else { return None; };
        self.project.data.definition(&self.symbol_tree, *id)
    }

    /// 替换旧符号表之前保存原定义的路径。跨提交未验证定义，绝不靠同名符号定位。
    pub(crate) fn revalidate_project_entry(&mut self, next: &ProjectTree) {
        let target = match self.pending_entry.as_ref() {
            Some(WikiEnterTarget::Symbol(qn)) if !self.project.data.commit_oid.is_empty()
                && self.project.data.commit_oid != next.commit_oid => {
                self.project_definition(qn).map(|(path, _)| path.to_owned())
            }
            Some(WikiEnterTarget::File(path)) => Some(path.clone()),
            _ => return,
        };
        self.pending_entry = Some(match target.filter(|path| next.files.contains_key(path)) {
            Some(path) => WikiEnterTarget::File(path),
            None => {
                self.error = Some(ui_i18n::encode(msg::MISSING, &[]));
                WikiEnterTarget::Page("overview".into())
            }
        });
    }

    pub(crate) fn accepts_lens(&self, lens: &SymbolLensModel) -> bool {
        lens.commit_oid == self.head_commit_oid && self.project_definition(&lens.qualified_name)
            .is_some_and(|(path, sym)| path == lens.file_path && sym.start_line == lens.start_line
                && sym.end_line == lens.end_line && sym.qualified_name == lens.qualified_name)
    }

    fn valid_project_node(&self, node: &Node) -> bool {
        match node {
            Node::Path(path) => self.project.data.files.contains_key(path)
                || self.project.data.entries_by_dir.contains_key(Path::new(path)),
            Node::Symbol(path, qn) => self.project_definition(qn).is_some_and(|(p, s)| p == path && &s.qualified_name == qn),
        }
    }

    pub(super) fn project_selected_symbol(&self) -> Option<Node> {
        let WikiActiveView::Symbol(qn) = &self.active_view else { return None; };
        self.project_definition(qn).map(|(path, _)| Node::Symbol(path.into(), qn.clone()))
    }

    fn project_preferences(&self) -> Preferences {
        let active = match &self.active_view {
            WikiActiveView::File(path) => Some(Node::Path(path.clone())),
            WikiActiveView::Symbol(_) => self.project_selected_symbol(),
            _ => None,
        };
        Preferences {
            project_tab: self.left_tab == WikiLeftTab::Symbols,
            knowledge: Some(self.knowledge.expanded_ids()),
            expanded: self.project.expanded.clone(), selection: self.project.selection.clone(),
            page: self.project.selected_page.clone(), active, commit: self.head_commit_oid.clone(),
        }
    }
}

impl RepositoryView {
    pub(crate) fn wiki_project_files_message() -> ui_i18n::UiMessage { msg::FILES }

    /// 复用已有工作台加载代际。持久化节点只保存路径和限定名，不保存 SQLite 行 ID。
    pub(crate) fn install_wiki_project(&mut self, data: Arc<ProjectTree>, saved: Option<String>) {
        let first = self.wiki.project.data.commit_oid.is_empty();
        let changed = self.wiki.project.data.commit_oid != data.commit_oid;
        self.wiki.project.data = data;
        self.wiki.symbol_rows.take();
        self.wiki.symbol_lens_request_id = self.wiki.symbol_lens_request_id.wrapping_add(1);
        self.wiki.symbol_lens_loading = false;
        self.wiki.symbol_lens = None;
        self.wiki.omni_request_id = self.wiki.omni_request_id.wrapping_add(1);
        self.wiki.omni_loading = false;
        self.wiki.omni_results = OmniSearchResults::default();
        let prefs = if first {
            saved.as_deref().and_then(|value| serde_json::from_str::<Preferences>(value).ok()).unwrap_or_default()
        } else { self.wiki.project_preferences() };
        if changed { self.wiki.nav_history.clear(); }
        self.wiki.project.expanded = prefs.expanded.into_iter().filter(|n| self.wiki.valid_project_node(n)).collect();
        self.wiki.project.selection = prefs.selection.filter(|n| self.wiki.valid_project_node(n));
        self.wiki.project.selected_page = prefs.page.filter(|s| self.wiki.pages.iter().any(|p| p.slug == *s));
        if first {
            if let Some(ids) = prefs.knowledge { self.wiki.knowledge.restore_expanded(ids); }
            if prefs.project_tab { self.wiki.left_tab = WikiLeftTab::Symbols; }
            if let Some(slug) = &self.wiki.project.selected_page {
                self.wiki.active_view = WikiActiveView::Module(slug.clone());
            }
            if let Some(node) = prefs.active.filter(|n| self.wiki.valid_project_node(n)) {
                self.wiki.active_view = match node {
                    Node::Symbol(_, qn) if prefs.commit == self.wiki.head_commit_oid => WikiActiveView::Symbol(qn),
                    Node::Path(path) | Node::Symbol(path, _) => WikiActiveView::File(path),
                };
            }
        } else if changed && let WikiActiveView::Symbol(_) = &self.wiki.active_view {
            // 换提交后不能用旧限定名认领新定义。没有定义证据时最多恢复到同路径文件。
            self.wiki.active_view = self.wiki.project.selection.as_ref()
                .filter(|n| self.wiki.project.data.files.contains_key(n.path()))
                .map(|n| WikiActiveView::File(n.path().into())).unwrap_or_default();
        }
        if let WikiActiveView::File(path) = &self.wiki.active_view
            && !self.wiki.project.data.files.contains_key(path) {
            self.wiki.active_view = WikiActiveView::default();
            self.status = ui_i18n::encode(msg::MISSING, &[]);
        }
        if first && let Some(node) = self.wiki.project.selection.clone() {
            self.reveal_project(node);
        }
    }

    pub(crate) fn finish_project_lens_scroll(&mut self) {
        if let Some(offset) = self.wiki.project.pending_scroll.take() {
            self.scroll_handle("wiki-content-scroll").set_offset(offset);
        }
    }

    pub(crate) fn save_wiki_project(&self) {
        let Some(repo) = self.repo_path.as_deref() else { return; };
        if self.wiki.project.data.commit_oid.is_empty() { return; }
        let prefs = self.wiki.project_preferences();
        let storage = self.storage.clone();
        let key = preferences_key(repo);
        let counter = Arc::clone(&self.wiki.project.save_counter);
        let generation = counter.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let lock = Arc::clone(&self.wiki.project.save_lock);
        self.tasks.spawn(TaskKind::Short, move || {
            if let Ok(value) = serde_json::to_string(&prefs)
                && let Ok(_guard) = lock.lock() && counter.load(Ordering::Relaxed) == generation {
                let _ = storage.set_meta_value(&key, &value);
            }
        });
    }

    pub(super) fn wiki_begin_read(&mut self, target: WikiActiveView, push: bool) {
        let changed = self.wiki.active_view != target;
        let content = self.scroll_handle("wiki-content-scroll");
        if changed && push {
            let history = History {
                target: self.wiki.active_view.clone(), commit: self.wiki.head_commit_oid.clone(),
                knowledge: self.wiki.knowledge.history(self.wiki.filter_stale_only),
                tab: self.wiki.left_tab, selection: self.wiki.project.selection.clone(),
                page: self.wiki.project.selected_page.clone(), body: content.offset(),
                document: self.wiki.reader.position(),
                left: self.uniform_scroll_handle("wiki-left-scroll").0.borrow().base_handle.offset(),
                project: self.uniform_scroll_handle(SCROLL).0.borrow().base_handle.offset(),
                expanded: self.wiki.project.expanded.clone(), folded: self.wiki.project.folded_matches.clone(),
                query: self.wiki_project_filter.value.clone(), show_extra: self.wiki.project.show_extra,
            };
            self.wiki.nav_history.push(history);
        }
        if changed {
            content.set_offset(point(px(0.), px(0.)));
            self.wiki.project.limits.clear();
            self.wiki.reader.restore(None);
            self.wiki.find_scroll_pending = false;
        }
        self.wiki.project.pending_scroll = None;
        self.wiki.active_view = target;
        self.wiki.pending_reverse_lookup = None;
        self.wiki.narrow_tab = WikiNarrowTab::Doc;
        self.wiki.omni_open = false;
        self.wiki.omni_loading = false;
        self.wiki.symbol_lens_loading = false;
        self.wiki.symbol_lens_request_id = self.wiki.symbol_lens_request_id.wrapping_add(1);
        self.wiki.symbol_lens = None;
        if self.wiki.find_open { self.refresh_wiki_find(false); }
    }

    pub(super) fn restore_wiki_history(&mut self, item: History) {
        if self.wiki.head_commit_oid != item.commit { return; }
        match item.target {
            WikiActiveView::Module(slug) => self.wiki_open_module_page(slug, false),
            WikiActiveView::Symbol(qn) | WikiActiveView::Candidates(qn) => self.wiki_open_symbol_lens(qn, false),
            WikiActiveView::File(path) => self.wiki_open_file(path, false),
        }
        self.wiki.filter_stale_only = self.wiki.knowledge.restore_history(item.knowledge);
        self.wiki_project_filter.set_value(item.query);
        self.wiki.project.show_extra = item.show_extra;
        self.wiki.project.expanded = item.expanded;
        self.wiki.project.folded_matches = item.folded;
        self.wiki.project.selected_page = item.page;
        self.wiki.project.selection = item.selection.clone();
        self.wiki.project.cursor = item.selection;
        self.wiki.left_tab = item.tab;
        self.wiki.symbol_rows.take();
        for (name, offset) in [("wiki-left-scroll", item.left), (SCROLL, item.project)] {
            let handle = self.uniform_scroll_handle(name);
            let mut state = handle.0.borrow_mut();
            state.deferred_scroll_to_item = None;
            state.base_handle.set_offset(offset);
        }
        if item.document.is_some() { self.wiki.reader.restore(item.document); }
        if self.wiki.symbol_lens_loading { self.wiki.project.pending_scroll = Some(item.body); }
        else { self.scroll_handle("wiki-content-scroll").set_offset(item.body); }
        self.save_wiki_project();
    }

    pub(crate) fn wiki_open_file(&mut self, path: String, push_history: bool) {
        if !self.wiki.project.data.files.contains_key(&path) || self.wiki.project.data.commit_oid != self.wiki.head_commit_oid {
            self.status = ui_i18n::encode(msg::MISSING, &[]);
            return;
        }
        self.wiki_begin_read(WikiActiveView::File(path.clone()), push_history);
        self.wiki.left_tab = WikiLeftTab::Symbols;
        self.reveal_project(Node::Path(path));
        self.save_wiki_project();
    }

    pub(super) fn wiki_open_file_at_line(&mut self, path: String, line: Option<u32>, push: bool) {
        if let Some(line) = line && let Some(group) = self.wiki.project.data.files.get(&path).and_then(|f| f.group)
            && let Some(symbols) = self.wiki.symbol_tree.get(group)
            && let Some(sym) = definition_at_line(&symbols.symbols, line) {
            self.wiki_open_symbol_lens(sym.qualified_name.clone(), push);
        } else { self.wiki_open_file(path, push); }
    }

    pub(super) fn resolve_wiki_symbol(&mut self, name: String, push: bool) -> Option<(String, String, i64)> {
        if self.wiki.project.data.commit_oid != self.wiki.head_commit_oid { return None; }
        let Some((path, sym)) = self.wiki.project_definition(&name) else {
            if self.wiki.project.data.candidates(&name).is_empty() {
                self.status = ui_i18n::encode(msg::MISSING, &[]);
            } else {
                self.wiki_begin_read(WikiActiveView::Candidates(name), push);
                self.wiki.left_tab = WikiLeftTab::Symbols;
            }
            return None;
        };
        let (path, qn, id) = (path.to_owned(), sym.qualified_name.clone(), sym.definition_id);
        self.wiki_begin_read(WikiActiveView::Symbol(qn.clone()), push);
        self.wiki.left_tab = WikiLeftTab::Symbols;
        self.reveal_project(Node::Symbol(path.clone(), qn.clone()));
        if push { self.save_wiki_project(); }
        Some((qn, path, id))
    }

    pub(super) fn select_wiki_module(&mut self, slug: String, push: bool) {
        if slug != "overview" && !self.wiki.pages.iter().any(|p| p.slug == slug) {
            self.status = ui_i18n::encode(msg::MISSING, &[]);
            return;
        }
        self.wiki_begin_read(WikiActiveView::Module(slug.clone()), push);
        self.wiki.project.selected_page = Some(slug);
        self.wiki.left_tab = WikiLeftTab::Outline;
        self.reveal_knowledge_page();
        self.save_wiki_project();
    }
}

#[cfg(test)]
#[path = "../tests/wiki_project.rs"]
mod tests;

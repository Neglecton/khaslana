//! Wiki 总览和模块按可见范围排版。页头、正文、引文共用同一个滚动位置。

use super::*;
use crate::markdown_view::{MdHeadingToc, MdRows, extract_markdown_toc};
use gpui::{ListAlignment, ListOffset, ListState};
use gpui_kit::base::Scrollbar;
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Debug)]
pub(super) struct Position {
    slug: String,
    version: u64,
    top: ListOffset,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Reader {
    current: Option<Rc<Document>>,
    resume: Option<Position>,
}

impl Reader {
    pub(super) fn document(&self) -> Option<&Rc<Document>> {
        self.current.as_ref()
    }

    pub(super) fn is_current(&self, doc: &Rc<Document>) -> bool {
        self.current.as_ref().is_some_and(|current| Rc::ptr_eq(current, doc))
    }

    pub(super) fn position(&self) -> Option<Position> {
        self.current.as_ref().map(|doc| Position {
            slug: doc.slug.clone(), version: doc.version, top: doc.list.logical_scroll_top(),
        }).or_else(|| self.resume.clone())
    }

    pub(super) fn restore(&mut self, position: Option<Position>) {
        // 查找栏打开时，切页会先为命中计数建立文档，直接在该文档上恢复位置。
        if let (Some(doc), Some(saved)) = (&self.current, &position)
            && doc.slug == saved.slug && doc.version == saved.version
        {
            doc.list.scroll_to(saved.top);
            return;
        }
        self.current = None;
        self.resume = position;
    }

    pub(super) fn invalidate(&mut self, slug: Option<&str>) {
        if let Some(doc) = &self.current && slug.is_none_or(|s| s == doc.slug) {
            self.resume = self.position();
            self.current = None;
        }
    }

    fn install(&mut self, doc: Document) -> Rc<Document> {
        let position = self.position();
        self.resume = None;
        if let Some(position) = position
            && position.slug == doc.slug && position.version == doc.version
        {
            doc.list.scroll_to(position.top);
        }
        let doc = Rc::new(doc);
        self.current = Some(doc.clone());
        doc
    }
}

#[derive(Debug)]
struct Matches {
    query: String,
    case_sensitive: bool,
    offsets: Rc<Vec<usize>>,
}

#[derive(Debug)]
pub(super) struct Document {
    slug: String,
    version: u64,
    page_index: usize,
    preview: Option<(u64, u64, usize)>,
    rows: MdRows,
    citations: Vec<usize>,
    prev_page: Option<(String, String)>,
    next_page: Option<(String, String)>,
    pub(super) toc: Vec<MdHeadingToc>,
    pub(super) symbols: Vec<(String, String)>,
    matches: RefCell<Option<Matches>>,
    pub(super) list: ListState,
    /// 记录最近一次滚动基准与 TOC 手动点击目标，供右栏 TOC 导轨高亮当前章节。
    toc_focus: std::cell::Cell<Option<(usize, usize)>>,
    #[cfg(test)]
    rendered: std::cell::Cell<usize>,
}

/// 按知识目录前序计算当前页面相邻的上一页与下一页（仅取存在对应文档记录的节点）。
pub(super) fn catalog_neighbor_pages(
    catalog: &khaslana::wiki::catalog::WikiCatalog,
    pages: &[WikiPageRecord],
    current_slug: &str,
) -> (Option<(String, String)>, Option<(String, String)>) {
    let page_map: HashMap<&str, &WikiPageRecord> =
        pages.iter().map(|page| (page.slug.as_str(), page)).collect();
    let mut ordered: Vec<(String, String)> = Vec::new();
    let mut seen = HashSet::new();
    for (_, node) in catalog.depth_first().unwrap_or_default() {
        let Some(slug) = node.slug.as_deref() else { continue };
        let Some(page) = page_map.get(slug) else { continue };
        if !seen.insert(slug) { continue; }
        let title = if node.title.trim().is_empty() {
            page.title.clone()
        } else {
            node.title.clone()
        };
        ordered.push((slug.to_owned(), title));
    }
    let Some(pos) = ordered.iter().position(|(slug, _)| slug == current_slug) else {
        return (None, None);
    };
    let prev = pos.checked_sub(1).and_then(|idx| ordered.get(idx).cloned());
    let next = ordered.get(pos + 1).cloned();
    (prev, next)
}

impl Document {
    fn new(page: &WikiPageRecord, page_index: usize, source: &str, job: Option<&ActiveWikiJob>) -> Self {
        let preview = job.map(|job| (job.job_id, job.preview_generation, job.received_chars));
        // 正文在安装新页面时显式失效。只在建索引时计算版本，供返回历史时核对。
        let mut version = std::collections::hash_map::DefaultHasher::new();
        if let Some((id, generation, _)) = preview {
            (id, generation).hash(&mut version);
        } else {
            page.base_commit_oid.hash(&mut version);
            source.hash(&mut version);
        }
        let blocks = Arc::new(parse_markdown_blocks(source));
        let mut toc = Vec::new();
        let mut citations = Vec::new();
        let mut symbols = Vec::new();
        if preview.is_none() {
            toc = extract_markdown_toc(&blocks);
            let mut seen = HashSet::new();
            for qn in &page.focus_symbols {
                if seen.insert(qn) {
                    let short = qn.rsplit([':', '.']).next().unwrap_or(qn);
                    symbols.push((qn.clone(), short.to_owned()));
                }
            }
            for (index, cite) in page.verified_citations.iter().enumerate() {
                if khaslana::wiki::project_tree::allowed_path(&cite.file_path) {
                    citations.push(index);
                }
                if let Some(qn) = &cite.qualified_name && seen.insert(qn) {
                    symbols.push((qn.clone(), cite.label.clone()));
                }
            }
        }
        let rows = MdRows::new(blocks);
        let count = 1 + rows.len() + citations.len();
        Self {
            slug: page.slug.clone(), version: version.finish(), page_index, preview, rows, citations,
            prev_page: None, next_page: None,
            toc, symbols, matches: RefCell::default(), list: ListState::new(count, ListAlignment::Top, px(360.)),
            toc_focus: std::cell::Cell::new(None),
            #[cfg(test)]
            rendered: std::cell::Cell::default(),
        }
    }

    fn with_neighbors(
        mut self,
        prev_page: Option<(String, String)>,
        next_page: Option<(String, String)>,
    ) -> Self {
        if self.preview.is_none() && (prev_page.is_some() || next_page.is_some()) {
            self.prev_page = prev_page;
            self.next_page = next_page;
            let count = 1 + self.rows.len() + self.citations.len() + 1;
            self.list = ListState::new(count, ListAlignment::Top, px(360.));
        }
        self
    }

    fn has_pager(&self) -> bool {
        self.preview.is_none() && (self.prev_page.is_some() || self.next_page.is_some())
    }

    /// 推算当前视口最接近的页内目录标题块，用于驱动右栏 Nuxt 风格左侧导轨高亮。
    pub(super) fn active_toc_block(&self) -> Option<usize> {
        if self.toc.is_empty() {
            return None;
        }
        let top_ix = self.list.logical_scroll_top().item_ix;
        // 若用户刚点击了某 TOC 项且滚动位置仍停在其目标行，直接保留该高亮避免跳动。
        if let Some((clicked_item_ix, clicked_block)) = self.toc_focus.get()
            && top_ix == clicked_item_ix
        {
            return Some(clicked_block);
        }
        if top_ix == 0 {
            return self.toc.first().map(|item| item.block_index);
        }
        let row_ix = top_ix.saturating_sub(1);
        let mut active = self.toc[0].block_index;
        for item in &self.toc {
            if let Some(heading_row) = self.rows.heading_row(item.block_index) {
                if heading_row <= row_ix {
                    active = item.block_index;
                } else {
                    break;
                }
            }
        }
        Some(active)
    }

    pub(super) fn offsets(&self, query: &str, case_sensitive: bool) -> Rc<Vec<usize>> {
        let mut cache = self.matches.borrow_mut();
        if let Some(hit) = &*cache && hit.query == query && hit.case_sensitive == case_sensitive {
            return hit.offsets.clone();
        }
        let offsets = Rc::new(self.rows.search_offsets(query, case_sensitive));
        *cache = Some(Matches { query: query.to_owned(), case_sensitive, offsets: offsets.clone() });
        offsets
    }

    pub(super) fn jump_to_heading(&self, block: usize) {
        if let Some(index) = self.rows.heading_row(block) {
            let item_ix = index + 1;
            self.toc_focus.set(Some((item_ix, block)));
            self.list.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
        }
    }

    fn jump_to_match(&self, offsets: &[usize], active: usize) {
        // 偏移表包含末尾哨兵。partition_point 的返回值已包含页头占用的一行。
        let item_ix = offsets.partition_point(|&offset| offset <= active);
        if item_ix > 0 && item_ix < offsets.len() {
            self.list.scroll_to(ListOffset { item_ix, offset_in_item: px(0.) });
        }
    }

    fn frame(&self, render: impl FnMut(usize, &mut Window, &mut gpui::App) -> gpui::AnyElement + 'static) -> gpui::AnyElement {
        let state = self.list.clone();
        let previous_width = state.viewport_bounds().size.width;
        let list = gpui::list(state.clone(), render).with_sizing_behavior(ListSizingBehavior::Auto).size_full();
        div().id("wiki-document").relative().flex_1().min_h(px(0.)).min_w(px(0.)).overflow_hidden()
            .child(list)
            // gpui-pre 0.3.5 在首次布局和宽度变化时清空高度提示。等列表测完可见行
            // 再补未测行的估值，保留实测高度并让滚动条从首帧就能拖到远处。
            .child(gpui::canvas(move |_, _, _| {
                if state.viewport_bounds().size.width != previous_width {
                    state.clone().with_uniform_item_height(px(72.));
                }
            }, |_, _, _, _| {}).absolute().size(px(0.)))
            .child(Scrollbar::vertical(&self.list)).into_any_element()
    }
}

impl WikiTabState {
    pub(crate) fn invalidate_reader_page(&mut self, slug: &str) {
        self.reader.invalidate(Some(slug));
    }
}

impl RepositoryView {
    pub(super) fn wiki_document(&mut self) -> Option<Rc<Document>> {
        let WikiActiveView::Module(slug) = &self.wiki.active_view else { return None; };
        let index = self.wiki.pages.iter().position(|p| &p.slug == slug).unwrap_or(0);
        let page = self.wiki.pages.get(index)?;
        let stream = self.wiki_body_job(WikiJobKind::Pages, &page.slug)
            .and_then(|job| job.preview().map(|text| (job, text)));
        let (prev_page, next_page) = if stream.is_none() {
            catalog_neighbor_pages(&self.wiki.catalog, &self.wiki.pages, &page.slug)
        } else {
            (None, None)
        };
        if let Some(doc) = &self.wiki.reader.current
            && doc.page_index == index && doc.slug == page.slug
            && doc.prev_page == prev_page && doc.next_page == next_page
            && doc.preview == stream.map(|(job, _)| (job.job_id, job.preview_generation, job.received_chars))
        {
            return Some(doc.clone());
        }
        let doc = match stream {
            Some((job, preview)) => Document::new(page, index, preview, Some(job)),
            None => {
                let source = self.wiki.catalog.reading_markdown(page, &self.wiki.pages);
                Document::new(page, index, &source, None).with_neighbors(prev_page, next_page)
            }
        };
        Some(self.wiki.reader.install(doc))
    }

    pub(super) fn render_wiki_document(
        &self, doc: Rc<Document>, show_maximize: bool, max_width: f32, cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_base_lost = matches!(self.wiki.staleness.get(&doc.slug), Some(PageStaleness::BaseUnavailable { .. }));
        let running = self.wiki_body_job(WikiJobKind::Pages, &doc.slug).is_some();
        let link = (!running && !is_base_lost).then(|| {
            let entity = cx.entity().downgrade();
            Arc::new(move |uri: &str, _: &mut Window, app: &mut gpui::App| {
                let _ = entity.update(app, |this, cx| {
                    this.wiki_handle_uri(uri);
                    cx.notify();
                });
            }) as MdLinkHandler
        });
        let copy = doc.preview.is_none().then(|| self.wiki_code_copy_handler(cx));
        let search = self.wiki_markdown_search_highlight();
        let offsets = search.as_ref().map(|s| doc.offsets(&s.query, s.case_sensitive));
        if self.wiki.find_scroll_pending && let Some(offsets) = &offsets {
            doc.jump_to_match(offsets, self.wiki.find_current);
        }
        let prefix = format!("wiki-md-{:?}-{}-{}", self.active_tab_id(), doc.slug, doc.version);
        let count = doc.list.item_count();
        let data = doc.clone();
        doc.frame(cx.processor(move |this, index: usize, _, cx| {
            #[cfg(test)]
            data.rendered.set(data.rendered.get() + 1);
            let Some(page) = this.wiki.pages.get(data.page_index).filter(|p| p.slug == data.slug) else {
                return div().into_any_element();
            };
            let content = if index == 0 {
                this.render_wiki_module_header(page, show_maximize, cx).pt(px(20.)).pb(px(16.)).into_any_element()
            } else if index <= data.rows.len() {
                let row = index - 1;
                let offset = offsets.as_ref().map_or(0, |offsets| offsets[row]);
                data.rows.render(row, &prefix, link.as_ref(), copy.as_ref(), search.as_ref(), offset)
            } else if index <= data.rows.len() + data.citations.len() {
                let citation = index - data.rows.len() - 1;
                let total_citations = data.citations.len();
                let cite = &page.verified_citations[data.citations[citation]];
                div().flex().flex_col()
                    .when(citation == 0, |body| {
                        body.mt(px(20.)).pt(px(14.)).border_t_1()
                            .border_color(rgb(ui_theme::BORDER_MUTED))
                            .child(
                                div().flex().items_center().justify_between().gap(px(8.)).pb(px(8.))
                                    .child(
                                        div().text_size(px(ui_theme::TYPE_META))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                                            .child(khaslana::ui_i18n::text(messages::VERIFIED_SOURCES_TITLE)),
                                    )
                                    .child(
                                        div().px(px(7.)).py(px(1.5))
                                            .rounded(px(ui_theme::RADIUS_PILL))
                                            .bg(rgb(ui_theme::SURFACE_SUNKEN))
                                            .font_family("Consolas")
                                            .text_size(px(10.5))
                                            .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                            .child(khaslana::ui_i18n::format(
                                                messages::SOURCES_COUNT_BADGE,
                                                &[("count", &total_citations.to_string())],
                                            )),
                                    ),
                            )
                    })
                    .child(this.project_citation(page, cite, is_base_lost, cx))
                    .into_any_element()
            } else if data.has_pager() {
                this.render_wiki_pager_row(&data.slug, data.prev_page.as_ref(), data.next_page.as_ref(), cx)
                    .into_any_element()
            } else {
                div().into_any_element()
            };
            div().flex().flex_col().items_center().w_full().min_w(px(0.)).px(px(24.))
                .when(index + 1 == count, |row| row.pb(px(28.)))
                .child(div().flex().flex_col().w_full().min_w(px(0.)).max_w(px(max_width)).child(content))
                .into_any_element()
        }))
    }

    /// 文末 Nuxt 风格「上一页 / 下一页」翻页卡片：按知识目录前序串联阅读流。
    fn render_wiki_pager_row(
        &self,
        current_slug: &str,
        prev: Option<&(String, String)>,
        next: Option<&(String, String)>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let tab = self.active_tab_id();
        let pager_card = |id: String, dir_label: String, title: String, target_slug: String, align_right: bool, cx: &mut Context<Self>| {
            let accessible = format!("{dir_label}: {title}");
            settings_content_button(id, accessible, SettingsButtonTone::Secondary, true, cx)
                .flex_1()
                .min_w(px(180.0))
                .h_auto()
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(ui_theme::RADIUS_MD))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.active_tab_id() == tab {
                        this.wiki_open_module_page(target_slug.clone(), true);
                        cx.notify();
                    }
                }))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .w_full()
                        .min_w(px(0.0))
                        .gap(px(3.0))
                        .when(align_right, |col| col.items_end())
                        .when(!align_right, |col| col.items_start())
                        .child(
                            div()
                                .text_size(px(ui_theme::TYPE_META))
                                .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                .child(dir_label),
                        )
                        .child(
                            div()
                                .max_w_full()
                                .truncate()
                                .text_size(px(13.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(ui_theme::PRIMARY))
                                .child(title),
                        ),
                )
        };

        let left_slot = if let Some((slug, title)) = prev {
            pager_card(
                format!("wiki-pager-prev-{tab:?}-{current_slug}-{slug}"),
                format!("← {}", khaslana::ui_i18n::text(messages::PAGER_PREV)),
                title.clone(),
                slug.clone(),
                false,
                cx,
            )
            .into_any_element()
        } else {
            div().flex_1().min_w(px(0.0)).into_any_element()
        };

        let right_slot = if let Some((slug, title)) = next {
            pager_card(
                format!("wiki-pager-next-{tab:?}-{current_slug}-{slug}"),
                format!("{} →", khaslana::ui_i18n::text(messages::PAGER_NEXT)),
                title.clone(),
                slug.clone(),
                true,
                cx,
            )
            .into_any_element()
        } else {
            div().flex_1().min_w(px(0.0)).into_any_element()
        };

        div()
            .flex()
            .flex_wrap()
            .items_stretch()
            .gap(px(12.0))
            .mt(px(20.0))
            .pt(px(16.0))
            .border_t_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .child(left_slot)
            .child(right_slot)
    }
}

#[cfg(test)]
#[path = "../tests/wiki_reader.rs"]
mod tests;

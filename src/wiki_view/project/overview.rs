use super::*;

const PAGE: usize = 40;

fn section_heading(title: &'static str, count: Option<usize>) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .pt(px(8.0))
        .pb(px(4.0))
        .child(
            div()
                .text_size(px(ui_theme::TYPE_META))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .child(title),
        )
        .when_some(count, |row, n| {
            row.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(ui_theme::RADIUS_PILL))
                    .bg(rgb(ui_theme::SURFACE_SUNKEN))
                    .font_family("Consolas")
                    .text_size(px(10.5))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(n.to_string()),
            )
        })
}

fn detail(value: impl Into<gpui::SharedString>) -> gpui::Div {
    div().min_w(px(0.)).text_size(px(ui_theme::TYPE_BODY)).text_color(rgb(ui_theme::CONTENT_SECONDARY)).child(value.into())
}

fn meta_chip(label: impl Into<gpui::SharedString>, mono: bool) -> gpui::Div {
    div()
        .flex_none()
        .px(px(8.0))
        .py(px(2.0))
        .rounded(px(ui_theme::RADIUS_XS))
        .border_1()
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .bg(rgb(ui_theme::SURFACE_SUNKEN))
        .when(mono, |chip| chip.font_family("Consolas"))
        .text_size(px(ui_theme::TYPE_META))
        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
        .child(label.into())
}

fn language_name(path: &str) -> String {
    let ext = path.rsplit('/').next().and_then(|s| s.rsplit_once('.')).map(|(_, ext)| ext.to_ascii_lowercase());
    match ext.as_deref() {
        Some("rs") => "Rust", Some("py" | "pyi") => "Python", Some("js" | "jsx" | "mjs" | "cjs") => "JavaScript",
        Some("ts" | "tsx") => "TypeScript", Some("go") => "Go", Some("kt" | "kts") => "Kotlin",
        Some("java") => "Java", Some("cs") => "C#", Some("cpp" | "cc" | "hpp" | "cxx") => "C++",
        Some("md" | "markdown") => "Markdown", Some("sh") => "Shell", Some("ps1") => "PowerShell",
        Some(ext) if !ext.is_empty() => return ext.to_ascii_uppercase(),
        _ => text(msg::UNKNOWN),
    }.to_owned()
}

impl RepositoryView {
    /// 页尾源码证据：Mintlify property-row 紧凑单行布局（左：标签与等宽路径行号；右：小尺寸定位按钮）。
    pub(in crate::wiki_view) fn project_citation(
        &self, page: &WikiPageRecord, cite: &khaslana::wiki::VerifiedCitation,
        unavailable: bool, cx: &mut Context<Self>,
    ) -> gpui::Div {
        let tab = self.active_tab_id();
        let base = page.base_commit_oid.clone();
        let current = self.wiki.head_commit_oid.clone();
        let path = cite.file_path.clone();
        let source_path = path.clone();
        let lines = cite.start_line.map(|start| start as usize..=cite.end_line.unwrap_or(start).max(start) as usize);
        let location = lines.as_ref().map(|l| format!("{path}:L{}–L{}", l.start(), l.end())).unwrap_or_else(|| path.clone());
        let id = format!("wiki-cite-{tab:?}-{}-{}-{}", page.slug, cite.uri, location);
        let valid = !unavailable && !base.is_empty();
        let can_locate = self.wiki.project.data.files.contains_key(&path);
        // 旧版本的行号不能套用到当前树。没有同一提交的定义证据时仅打开文件概览。
        let definition = cite.qualified_name.clone().filter(|qn| base == current
            && self.wiki.project_definition(qn).is_some_and(|(file, s)| file == path && s.qualified_name == *qn));
        let tooltip = text(if valid { msg::SOURCE_REVISION } else { msg::MISSING_BASE });
        let show_label = !cite.label.trim().is_empty() && cite.label != location && cite.label != path;

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .min_w(px(0.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(180.0))
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .when(show_label, |row| {
                        row.child(
                            div()
                                .text_size(px(ui_theme::TYPE_BODY))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .child(cite.label.clone()),
                        )
                    })
                    .child(
                        div()
                            .min_w(px(0.0))
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .bg(rgb(ui_theme::SURFACE_SUNKEN))
                            .font_family("Consolas")
                            .text_size(px(ui_theme::TYPE_META))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .truncate()
                            .child(location),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        settings_command_button(
                            format!("{id}-source"),
                            text(msg::SOURCE_REVISION),
                            SettingsButtonTone::Secondary,
                            valid,
                            cx,
                        )
                        .h(px(24.0))
                        .min_w(px(0.0))
                        .px(px(8.0))
                        .tooltip(tooltip)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if valid && this.active_tab_id() == tab && this.wiki.current_wiki_jump_commit_oid() == base {
                                this.open_browse_from_wiki(base.clone(), source_path.clone(), lines.clone());
                                cx.notify();
                            }
                        })),
                    )
                    .child(
                        settings_command_button(
                            format!("{id}-current"),
                            text(msg::CURRENT),
                            SettingsButtonTone::Quiet,
                            can_locate,
                            cx,
                        )
                        .h(px(24.0))
                        .min_w(px(0.0))
                        .px(px(8.0))
                        .tooltip(text(if can_locate { msg::CURRENT } else { msg::MISSING }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !can_locate || this.active_tab_id() != tab || this.wiki.head_commit_oid != current { return; }
                            if let Some(qn) = &definition { this.wiki_open_symbol_lens(qn.clone(), true); }
                            else { this.wiki_open_file(path.clone(), true); }
                            cx.notify();
                        })),
                    ),
            )
    }

    pub(super) fn project_source(&mut self, path: &str) {
        let data = &self.wiki.project.data;
        if data.commit_oid != self.wiki.head_commit_oid || !data.files.get(path).is_some_and(|f| !f.submodule) { return; }
        self.open_browse_from_wiki(data.commit_oid.clone(), path.into(), None);
    }

    pub(in crate::wiki_view) fn project_back_button(&self, cx: &mut Context<Self>) -> gpui::Div {
        div().flex().flex_none().when(!self.wiki.nav_history.is_empty(), |line| line.child(
            settings_command_button("wiki-project-back", text(messages::SYMBOL_NAV_BACK), SettingsButtonTone::Quiet, true, cx)
                .h(px(26.0))
                .min_w(px(0.))
                .px_2()
                .on_click(cx.listener(|this, _, _, cx| { this.wiki_navigate_back(); cx.notify(); }))
        ))
    }

    fn project_link(&self, id: String, caption: String, target: WikiActiveView, cx: &mut Context<Self>) -> gpui::AnyElement {
        let tab = self.active_tab_id();
        let commit = self.wiki.head_commit_oid.clone();
        settings_content_button(format!("wiki-link-{tab:?}-{id}"), caption.clone(), SettingsButtonTone::Quiet, true, cx)
            .w_full().min_w(px(0.)).px(px(10.0)).h(px(30.)).tooltip(caption.clone())
            .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(ui_theme::TYPE_BODY))
                .text_color(rgb(ui_theme::PRIMARY)).child(caption))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.active_tab_id() != tab || this.wiki.head_commit_oid != commit { return; }
                match &target {
                    WikiActiveView::File(path) => this.wiki_open_file(path.clone(), true),
                    WikiActiveView::Symbol(qn) | WikiActiveView::Candidates(qn) => this.wiki_open_symbol_lens(qn.clone(), true),
                    WikiActiveView::Module(slug) => this.wiki_open_module_page(slug.clone(), true),
                }
                cx.notify();
            })).into_any_element()
    }

    /// Mintlify property-row 风格符号行：左类型微章 + 等宽符号名，右行号对齐。
    fn project_symbol_property_row(
        &self,
        id: i64,
        show_path: bool,
        top_border: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let (path, sym) = self.wiki.project.data.definition(&self.wiki.symbol_tree, id)?;
        let tab = self.active_tab_id();
        let commit = self.wiki.head_commit_oid.clone();
        let qn = sym.qualified_name.clone();
        let (tag_bg, tag_fg) = super::symbol_kind_colors(&sym.label);
        let kind_short = super::short_symbol_label(&sym.label);
        let caption = ui_i18n::format(
            msg::MATCH,
            &[("name", &sym.qualified_name), ("path", path), ("line", &sym.start_line.to_string())],
        );
        let display_name = if show_path {
            sym.qualified_name.clone()
        } else {
            sym.name.clone()
        };
        let location = if show_path {
            format!("{path}:L{}", sym.start_line)
        } else {
            format!("L{}", sym.start_line)
        };
        Some(
            settings_content_button(
                format!("wiki-sym-prop-{tab:?}-{id}"),
                caption.clone(),
                SettingsButtonTone::Quiet,
                true,
                cx,
            )
            .w_full()
            .min_w(px(0.0))
            .h(px(32.0))
            .px(px(10.0))
            .rounded(px(0.0))
            .when(top_border, |row| row.border_t_1().border_color(rgb(ui_theme::BORDER_MUTED)))
            .tooltip(caption)
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.active_tab_id() != tab || this.wiki.head_commit_oid != commit { return; }
                this.wiki_open_symbol_lens(qn.clone(), true);
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .w_full()
                    .min_w(px(0.0))
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(rgb(tag_bg))
                                    .font_family("Consolas")
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(tag_fg))
                                    .child(kind_short),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .child(display_name),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family("Consolas")
                            .text_size(px(ui_theme::TYPE_META))
                            .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                            .child(location),
                    ),
            )
            .into_any_element(),
        )
    }

    fn project_limit(&self, group: &'static str) -> usize {
        self.wiki.project.limits.get(group).copied().unwrap_or(PAGE)
    }

    fn project_more(&self, group: &'static str, cx: &mut Context<Self>) -> gpui::AnyElement {
        settings_command_button(format!("wiki-more-{group}"), text(msg::MORE), SettingsButtonTone::Secondary, true, cx)
            .h(px(26.0))
            .on_click(cx.listener(move |this, _, _, cx| {
                *this.wiki.project.limits.entry(group).or_insert(PAGE) += PAGE;
                cx.notify();
            })).into_any_element()
    }

    pub(in crate::wiki_view) fn render_project_candidates(&self, name: &str, cx: &mut Context<Self>) -> gpui::Div {
        let limit = self.project_limit("candidates");
        let ids = self.wiki.project.data.candidates(name);
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(ui_theme::RADIUS_MD))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_PANEL))
            .overflow_hidden();
        for (idx, &id) in ids.iter().take(limit).enumerate() {
            if let Some(row) = self.project_symbol_property_row(id, true, idx > 0, cx) {
                list = list.child(row);
            }
        }
        let mut root = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(self.project_back_button(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pb(px(10.0))
                    .border_b_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .child(
                        div()
                            .text_size(px(18.0))
                            .font_weight(FontWeight::BOLD)
                            .font_family("Consolas")
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(name.to_owned()),
                    )
                    .child(detail(text(msg::AMBIGUOUS))),
            )
            .child(list);
        if ids.len() > limit { root = root.child(self.project_more("candidates", cx)); }
        root
    }

    /// 返回当前文档在知识目录中的完整祖先段（含可选可跳转 `slug` 与展示名），供面包屑与关联路径复用。
    pub(in crate::wiki_view) fn page_breadcrumb_segments(&self, page: &WikiPageRecord) -> Vec<(Option<String>, String)> {
        let nodes = &self.wiki.catalog.nodes;
        let mut node = nodes.iter().find(|n| n.slug.as_deref() == Some(page.slug.as_str()));
        let mut segments = Vec::new();
        while let Some(current) = node {
            let link_slug = current.slug.clone().filter(|slug| {
                slug != &page.slug && self.wiki.pages.iter().any(|p| p.slug == *slug)
            });
            segments.push((link_slug, current.title.clone()));
            if segments.len() >= nodes.len() { break; }
            node = current.parent.as_ref().and_then(|parent| nodes.iter().find(|n| &n.id == parent));
        }
        if segments.is_empty() {
            return vec![(None, page.title.clone())];
        }
        segments.reverse();
        segments
    }

    fn page_breadcrumb(&self, page: &WikiPageRecord) -> String {
        self.page_breadcrumb_segments(page)
            .into_iter()
            .map(|(_, title)| title)
            .collect::<Vec<_>>()
            .join(" / ")
    }

    pub(in crate::wiki_view) fn project_pages(&self, path: &str, qn: Option<&str>, cx: &mut Context<Self>) -> gpui::Div {
        let pages = self.wiki.project.data.related_pages(path, qn);
        let resolved: Vec<&WikiPageRecord> = pages
            .iter()
            .filter_map(|slug| self.wiki.pages.iter().find(|p| p.slug == *slug))
            .collect();
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(section_heading(text(msg::RELATED), (!resolved.is_empty()).then_some(resolved.len())));
        if resolved.is_empty() {
            return section.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .child(detail(text(msg::NO_PAGES))),
            );
        }

        let limit = self.project_limit("pages");
        let mut summary_box: Option<gpui::Div> = None;
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(ui_theme::RADIUS_MD))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_PANEL))
            .overflow_hidden();

        for (idx, page) in resolved.iter().take(limit).enumerate() {
            let title = self.page_breadcrumb(page);
            if summary_box.is_none() && qn.is_none() && !page.summary.trim().is_empty() {
                summary_box = Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .px(px(12.0))
                        .py(px(9.0))
                        .rounded(px(ui_theme::RADIUS_MD))
                        .border_1()
                        .border_color(rgb(ui_theme::BORDER_MUTED))
                        .bg(rgb(ui_theme::WB_SECTION_HEADER))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .line_height(px(20.0))
                                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                .child(page.summary.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(ui_theme::TYPE_META))
                                .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                .child(ui_i18n::format(msg::SUMMARY, &[("page", &title)])),
                        ),
                );
            }
            let row = div()
                .when(idx > 0, |r| r.border_t_1().border_color(rgb(ui_theme::BORDER_MUTED)))
                .child(self.project_link(
                    format!("page-{}", page.slug),
                    title,
                    WikiActiveView::Module(page.slug.clone()),
                    cx,
                ));
            list = list.child(row);
        }
        if let Some(box_div) = summary_box {
            section = section.child(box_div);
        }
        section = section.child(list);
        if resolved.len() > limit {
            section = section.child(self.project_more("pages", cx));
        }
        section
    }

    /// 结构化文件概览页：顶部操作条 + 轻量元数据头 + 关联知识目录 + Mintlify 风格符号表 + 依赖关系组。
    pub(in crate::wiki_view) fn render_project_file(&self, path: &str, maximize: bool, cx: &mut Context<Self>) -> gpui::Div {
        let data = &self.wiki.project.data;
        let Some(file) = data.files.get(path) else { return div().child(detail(text(msg::MISSING))); };
        let source = path.to_owned();
        let existing = self.wiki.catalog.specs.values().any(|spec| spec.template == "file" && spec.roots.len() == 1 && spec.roots[0] == path);
        let explain = path.to_owned();
        let tab = self.active_tab_id();
        let commit = self.wiki.head_commit_oid.clone();
        let short_oid = data.commit_oid.get(..7).unwrap_or(&data.commit_oid);
        let outgoing_visible: Vec<&String> = file
            .outgoing
            .iter()
            .filter(|p| data.visible(p, self.wiki.project.show_extra))
            .collect();
        let incoming_visible: Vec<&String> = file
            .incoming
            .iter()
            .filter(|p| data.visible(p, self.wiki.project.show_extra))
            .collect();
        let symbol_count = file
            .group
            .and_then(|i| self.wiki.symbol_tree.get(i))
            .map_or(0, |group| group.symbols.len());

        let top_bar = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .gap(px(8.0))
            .child(self.project_back_button(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.0))
                    .when(!file.submodule, |row| {
                        row.child(
                            settings_command_button(
                                "wiki-project-source",
                                text(msg::SOURCE),
                                SettingsButtonTone::Secondary,
                                true,
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.project_source(&source);
                                cx.notify();
                            })),
                        )
                    })
                    .when(!file.submodule, |row| {
                        let explain_commit = commit.clone();
                        row.child(
                            settings_command_button(
                                "wiki-file-explain",
                                text(if existing { msg::FILE_NOTE } else { msg::EXPLAIN_FILE }),
                                SettingsButtonTone::Primary,
                                existing || (self.wiki.ready_to_write() && self.active_wiki_job().is_none() && self.wiki.branch_mismatch.is_none()),
                                cx,
                            )
                            .h(px(28.0))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.active_tab_id() == tab && this.wiki.head_commit_oid == explain_commit {
                                    this.wiki_explain_file(&explain);
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .when(maximize, |row| row.child(self.wiki_reader_maximize_button("wiki-file-maximize", cx))),
            );

        let mut header = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pb(px(14.0))
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(ui_theme::PRIMARY_SUBTLE))
                            .font_family("Consolas")
                            .text_size(px(10.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(ui_theme::PRIMARY))
                            .child(text(msg::FILE_OVERVIEW_BADGE)),
                    )
                    .when(!file.submodule, |row| {
                        let lang_label = language_name(path);
                        let lang_tip = ui_i18n::format(msg::LANGUAGE, &[("language", &lang_label)]);
                        row.child(
                            meta_chip(lang_label, false)
                                .id("wiki-file-lang-chip")
                                .tooltip(move |_, cx| tooltip_text(lang_tip.clone(), cx)),
                        )
                    })
                    .when(!short_oid.is_empty(), |row| {
                        let commit_tip = ui_i18n::format(msg::COMMIT, &[("oid", &data.commit_oid)]);
                        row.child(
                            meta_chip(format!("@ {short_oid}"), true)
                                .id("wiki-file-commit-chip")
                                .tooltip(move |_, cx| tooltip_text(commit_tip.clone(), cx)),
                        )
                    })
                    .when(!file.submodule && symbol_count > 0, |row| {
                        row.child(meta_chip(
                            ui_i18n::format(msg::FILE_SYMBOLS_COUNT, &[("count", &symbol_count.to_string())]),
                            false,
                        ))
                    })
                    .when(!file.submodule && (!outgoing_visible.is_empty() || !incoming_visible.is_empty()), |row| {
                        row.child(meta_chip(
                            ui_i18n::format(
                                msg::FILE_LINKS_COUNT,
                                &[
                                    ("out", &outgoing_visible.len().to_string()),
                                    ("in", &incoming_visible.len().to_string()),
                                ],
                            ),
                            false,
                        ))
                    }),
            )
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(px(18.0))
                    .line_height(px(26.0))
                    .font_weight(FontWeight::BOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(path.to_owned()),
            );

        if file.submodule {
            header = header.child(detail(text(msg::SUBMODULE)));
            return div().flex().flex_col().gap(px(14.0)).min_w(px(0.)).child(top_bar).child(header);
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .min_w(px(0.))
            .child(top_bar)
            .child(header)
            .child(self.project_pages(path, None, cx));

        // 文件内符号（Mintlify property-row 风格）。
        let mut sym_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(section_heading(text(msg::SYMBOLS), (symbol_count > 0).then_some(symbol_count)));
        if !data.index_available {
            sym_section = sym_section.child(detail(text(msg::UNAVAILABLE)));
        } else if !file.indexed {
            sym_section = sym_section.child(detail(text(msg::UNINDEXED)));
        } else if let Some(group) = file.group.and_then(|i| self.wiki.symbol_tree.get(i)) && !group.symbols.is_empty() {
            let limit = self.project_limit("symbols");
            let mut list = div()
                .flex()
                .flex_col()
                .rounded(px(ui_theme::RADIUS_MD))
                .border_1()
                .border_color(rgb(ui_theme::BORDER_MUTED))
                .bg(rgb(ui_theme::WB_PANEL))
                .overflow_hidden();
            for (idx, sym) in group.symbols.iter().take(limit).enumerate() {
                if let Some(row) = self.project_symbol_property_row(sym.definition_id, false, idx > 0, cx) {
                    list = list.child(row);
                }
            }
            sym_section = sym_section.child(list);
            if group.symbols.len() > limit {
                sym_section = sym_section.child(self.project_more("symbols", cx));
            }
        } else {
            sym_section = sym_section.child(detail(text(msg::NO_SYMBOLS)));
        }
        body = body.child(sym_section);

        // 直接依赖与被引用（紧凑分组清单）。
        for (key, label, links, arrow) in [
            ("out", msg::OUTGOING, &outgoing_visible, "→"),
            ("in", msg::INCOMING, &incoming_visible, "←"),
        ] {
            let mut dep_section = div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(section_heading(text(label), (!links.is_empty()).then_some(links.len())));
            if links.is_empty() {
                dep_section = dep_section.child(detail(text(msg::NO_LINKS)));
            } else {
                let limit = self.project_limit(key);
                let mut list = div()
                    .flex()
                    .flex_col()
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::WB_PANEL))
                    .overflow_hidden();
                for (idx, other) in links.iter().take(limit).enumerate() {
                    let target_path = (*other).clone();
                    let link_commit = commit.clone();
                    let row = settings_content_button(
                        format!("wiki-link-{tab:?}-{key}-{other}"),
                        target_path.clone(),
                        SettingsButtonTone::Quiet,
                        true,
                        cx,
                    )
                    .w_full()
                    .min_w(px(0.0))
                    .h(px(30.0))
                    .px(px(10.0))
                    .rounded(px(0.0))
                    .when(idx > 0, |r| r.border_t_1().border_color(rgb(ui_theme::BORDER_MUTED)))
                    .tooltip(target_path.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.active_tab_id() != tab || this.wiki.head_commit_oid != link_commit { return; }
                        this.wiki_open_file(target_path.clone(), true);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .min_w(px(0.0))
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .flex_none()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_META))
                                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                    .child(arrow),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .font_family("Consolas")
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .text_color(rgb(ui_theme::PRIMARY))
                                    .child((*other).clone()),
                            ),
                    );
                    list = list.child(row);
                }
                dep_section = dep_section.child(list);
                if links.len() > limit {
                    dep_section = dep_section.child(self.project_more(key, cx));
                }
            }
            body = body.child(dep_section);
        }
        body
    }
}

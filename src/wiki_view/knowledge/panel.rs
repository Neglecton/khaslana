use super::*;
use gpui::{Div, SharedString};

const FORM_SCROLL: &str = "wiki-plan-form-scroll";
const PROGRESS_SCROLL: &str = "wiki-plan-progress-scroll";
pub(super) const PREVIEW_SCROLL: &str = "wiki-plan-preview-scroll";

pub(super) fn heading(value: impl Into<SharedString>) -> Div {
    div().text_size(px(ui_theme::TYPE_TITLE)).font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(ui_theme::CONTENT_PRIMARY)).child(value.into())
}

pub(super) fn caption(value: impl Into<SharedString>) -> Div {
    div().min_w(px(0.0)).whitespace_normal().text_size(px(ui_theme::TYPE_BODY))
        .text_color(rgb(ui_theme::CONTENT_SECONDARY)).child(value.into())
}

pub(super) fn notice(value: impl Into<SharedString>) -> Div {
    caption(value).text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))
}

pub(super) fn stack() -> Div {
    div().flex().flex_col().min_w(px(0.0)).w_full().gap_2()
}

pub(super) fn panel_frame(focus: &FocusHandle) -> Div {
    floating_panel().flex().flex_col().flex_1().min_w(px(0.0)).min_h(px(0.0)).overflow_hidden()
        .track_focus(focus)
}

pub(super) fn panel_header(title: UiMessage) -> Div {
    div().flex().flex_none().items_center().justify_between().flex_wrap().gap_2().p_3()
        .border_b_1().border_color(rgb(ui_theme::BORDER_MUTED))
        .child(heading(text(title)))
}

pub(super) fn panel_footer() -> Div {
    div().flex().flex_none().flex_wrap().items_center().justify_end().gap_2()
        .p_3().border_t_1().border_color(rgb(ui_theme::BORDER_MUTED))
}

pub(super) fn panel_content(scroll_id: &'static str, handle: gpui::ScrollHandle, body: Div, cx: &mut Context<RepositoryView>) -> AnyElement {
    let content = div().id(scroll_id).size_full().overflow_y_scroll().track_scroll(&handle)
        .child(div().flex().justify_center().w_full().px_4().py_3().child(body.max_w(px(780.0))));
    scrollable_frame_when(scroll_id, ScrollbarMode::Vertical, content.into_any_element(), handle, true, cx).into_any_element()
}

fn render_plan_stepper(current_step: u8) -> Div {
    let steps = [
        (0u8, msg::STEP_CONFIGURE),
        (1u8, msg::STEP_PLANNING),
        (2u8, msg::STEP_PREVIEW),
    ];
    let mut row = div().flex().flex_none().flex_wrap().items_center().gap(px(ui_theme::SPACE_2))
        .px_3().py_2().border_b_1().border_color(rgb(ui_theme::BORDER_MUTED))
        .bg(rgb(ui_theme::WB_SECTION_HEADER));
    for (idx, (step, label)) in steps.into_iter().enumerate() {
        if idx > 0 {
            row = row.child(div().text_size(px(ui_theme::TYPE_META))
                .text_color(rgb(ui_theme::CONTENT_TERTIARY)).child("→"));
        }
        let active = step == current_step;
        let done = step < current_step;
        let (bg, fg) = if active {
            (ui_theme::PRIMARY_SUBTLE, ui_theme::PRIMARY)
        } else if done {
            (ui_theme::FEEDBACK_SUCCESS_BG, ui_theme::FEEDBACK_SUCCESS_TEXT)
        } else {
            (ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_TERTIARY)
        };
        let caption_text = if done { format!("✓ {}", text(label)) } else { text(label).to_owned() };
        row = row.child(div().px(px(8.0)).py(px(2.0)).rounded(px(ui_theme::RADIUS_PILL))
            .bg(rgb(bg)).text_size(px(ui_theme::TYPE_META))
            .when(active, |pill| pill.font_weight(FontWeight::SEMIBOLD))
            .text_color(rgb(fg)).child(caption_text));
    }
    row
}

fn render_planning_checklist(current_stage: u8, stage_complete: bool) -> Div {
    let items = [
        (0u8, msg::PLAN_STAGE_PREPARE),
        (1u8, msg::PLAN_STAGE_EXPLORE),
        (2u8, msg::PLAN_STAGE_ORGANIZE),
        (3u8, msg::PLAN_STAGE_VERIFY),
    ];
    let mut list = stack().gap_1().p_3().rounded(px(ui_theme::RADIUS_MD))
        .border_1().border_color(rgb(ui_theme::BORDER_MUTED)).bg(rgb(ui_theme::WB_PANEL));
    for (stage, label) in items {
        let done = stage < current_stage || (stage == current_stage && stage_complete);
        let active = stage == current_stage && !stage_complete;
        let (icon, color) = if done {
            ("✓", ui_theme::FEEDBACK_SUCCESS_TEXT)
        } else if active {
            ("▸", ui_theme::PRIMARY)
        } else {
            ("·", ui_theme::CONTENT_TERTIARY)
        };
        list = list.child(div().flex().items_center().gap_2()
            .child(div().flex_none().w(px(14.0)).text_size(px(ui_theme::TYPE_BODY))
                .font_weight(FontWeight::BOLD).text_color(rgb(color)).child(icon))
            .child(div().flex_1().min_w(px(0.0)).whitespace_normal().text_size(px(ui_theme::TYPE_BODY))
                .when(active, |line| line.font_weight(FontWeight::SEMIBOLD))
                .text_color(rgb(if active { ui_theme::CONTENT_PRIMARY } else if done { ui_theme::CONTENT_SECONDARY } else { ui_theme::CONTENT_TERTIARY }))
                .child(text(label))));
    }
    list
}

impl RepositoryView {
    pub(crate) fn open_plan_settings(&mut self) {
        if self.wiki.knowledge.open || self.wiki.plan_preview.is_some() || self.wiki.split_review.is_some() { return; }
        self.wiki.knowledge.close_plan();
        self.wiki.knowledge.existing_job = self.active_wiki_job().map(|job| job.job_id);
        self.wiki.knowledge.draft = self.wiki.plan_config.clone();
        self.wiki.knowledge.open = true;
        self.wiki.omni_open = false;
        self.scroll_handle(FORM_SCROLL).set_offset(point(px(0.0), px(0.0)));
    }

    fn close_plan_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.wiki.split_review.is_some() { return; }
        // 打开设置前已有的后台任务不属于本次表单，关闭面板不能误取消它。
        if let Some(job) = self.active_wiki_job().filter(|j| Some(j.job_id) != self.wiki.knowledge.existing_job) {
            // 写入中的取消不能撤回已提交的事务，等待保存或应用完成再离开。
            if job.kind == WikiJobKind::Plan && !job.cancel_flag.load(Ordering::Acquire) {
                self.wiki.knowledge.cancelled = true;
                self.wiki_cancel_active_job();
                cx.notify();
            }
            return;
        }
        if self.wiki.plan_preview.is_some() && self.wiki.knowledge.split_slug.is_none() {
            self.wiki.plan_preview = None;
            self.wiki.plan_source = None;
            self.wiki.knowledge.error = None;
            cx.notify();
            return;
        }
        let focus = self.wiki.knowledge.return_focus.clone();
        self.dismiss_wiki_plan();
        if let Some(focus) = focus { window.focus(&focus, cx); }
        cx.notify();
    }

    fn plan_disabled_reason(&self, require_ai: bool) -> Option<UiMessage> {
        if self.active_wiki_job().is_some() { Some(msg::BUSY) }
        else if !self.wiki.ready_to_write() { Some(msg::READ_ONLY) }
        else if require_ai && !self.ai_settings.is_usable() { Some(msg::NEED_AI) }
        else if require_ai && self.wiki.snapshot.is_none() { Some(msg::INDEX_GAP) }
        else { None }
    }

    pub(super) fn split_disabled_reason(&self) -> Option<UiMessage> {
        if self.wiki.branch_mismatch.is_some() { return Some(msg::SPLIT_SYNC); }
        if let Some(reason) = self.plan_disabled_reason(true) { return Some(reason); }
        if self.wiki.snapshot.as_ref().is_none_or(|index| index.commit_oid != self.wiki.head_commit_oid) {
            return Some(msg::INDEX_GAP);
        }
        if let Some(slug) = &self.wiki.knowledge.split_slug
            && self.wiki.knowledge.split_origin.as_ref().is_none_or(|origin| !origin.matches(self, slug)) {
            return Some(msg::SPLIT_CHANGED);
        }
        None
    }

    pub(super) fn open_wiki_split(&mut self, origin: &tree::SplitOrigin, slug: &str) {
        if self.wiki.knowledge.open || self.wiki.plan_preview.is_some() || self.wiki.split_review.is_some()
            || self.active_dialog.is_some() || !origin.matches(self, slug) || self.split_disabled_reason().is_some() { return; }
        self.open_plan_settings();
        self.wiki.knowledge.split_slug = Some(slug.to_owned());
        self.wiki.knowledge.split_origin = Some(origin.clone());
        self.request_split_preview(slug.to_owned());
    }

    fn request_split_preview(&mut self, slug: String) {
        let wiki = &mut self.wiki;
        wiki.plan_preview = None;
        wiki.plan_source = None;
        wiki.error = None;
        wiki.knowledge.error = None;
        wiki.knowledge.preview_failed = false;
        wiki.knowledge.cancelled = false;
        self.scroll_handle(PROGRESS_SCROLL).set_offset(point(px(0.), px(0.)));
        self.request_wiki_split(slug);
    }

    fn submit_plan_form(&mut self, preview: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wiki.knowledge.open || self.wiki.knowledge.split_slug.is_some() || self.wiki.plan_preview.is_some() || self.active_dialog.is_some()
            || self.wiki.split_review.is_some() || self.plan_disabled_reason(preview).is_some() { return; }
        let Some(fields) = &self.wiki.knowledge.fields else { return };
        if fields.composing(window, cx) { return; }
        let config = self.wiki.knowledge.form_config();
        if let Err(err) = config.validate() {
            let focus = if config.strategy == "custom" && config.instructions.trim().is_empty() {
                &fields.instructions.truth.focus
            } else { &fields.roots.truth.focus };
            window.focus(focus, cx);
            self.wiki.knowledge.error = Some(wiki_error_text(err));
        } else {
            self.wiki.knowledge.error = None;
            self.wiki.knowledge.cancelled = false;
            self.wiki.knowledge.preview_failed = false;
            self.wiki.error = None;
            if let Some(focus) = &self.wiki.knowledge.panel_focus { window.focus(focus, cx); }
            if preview {
                self.scroll_handle(PROGRESS_SCROLL).set_offset(point(px(0.), px(0.)));
                self.request_wiki_plan(config);
            } else {
                self.save_wiki_plan_config(config);
            }
        }
        cx.notify();
    }

    /// 本地设置与 AI 请求共享表单。仅显式预览调用模型，键盘提交默认只保存配置。
    pub(in crate::wiki_view) fn render_plan_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let reviewing = self.wiki.split_review.is_some();
        let can_focus = if reviewing { self.top_overlay_kind() == crate::TopOverlayKind::None } else { self.active_dialog.is_none() };
        let wiki = &mut self.wiki;
        let split = wiki.knowledge.split_slug.is_some();
        if wiki.plan_preview.as_ref().is_some_and(|p| p.split_slug != wiki.knowledge.split_slug) {
            wiki.plan_preview = None;
            wiki.plan_source = None;
            wiki.knowledge.error = Some(ui_i18n::encode(msg::SPLIT_CHANGED, &[]));
        }
        let preview_id = wiki.preview_identity();
        let state = &mut wiki.knowledge;
        let new_preview = state.change_preview(preview_id);
        let first = state.panel_focus.is_none();
        let focus = state.panel_focus.clone().unwrap_or_else(|| cx.focus_handle());
        // 建议可能在其他浮层显示时到达，等浮层退出再记录返回目标和接管焦点。
        if first && (!reviewing || can_focus) {
            state.return_focus = window.focused(cx);
            state.panel_focus = Some(focus.clone());
        }
        if (first || new_preview) && can_focus { window.focus(&focus, cx); }
        if reviewing {
            return self.render_split_suggestions(&focus, new_preview, window, cx);
        }
        // 草案在确认前不改变结构，同一 plan_id 只做一次前序遍历。
        if new_preview && let Some(preview) = &wiki.plan_preview {
            state.error = None;
            match preview::preview_entries(preview) {
                Ok(entries) => state.preview_entries = entries,
                Err(err) => state.error = Some(wiki_error_text(err)),
            }
        }
        if !split && wiki.plan_preview.is_none() { state.ensure_fields(window, cx); }
        let preview = self.wiki.plan_preview.as_ref();
        let previewing = preview.is_some();
        let job = self.active_wiki_job();
        let own = job.filter(|j| Some(j.job_id) != self.wiki.knowledge.existing_job);
        let planning = own.filter(|j| j.kind == WikiJobKind::Plan);
        let cancelling = planning.is_some_and(|job| job.cancel_flag.load(Ordering::Acquire));
        let writing = own.is_some_and(|j| matches!(j.kind, WikiJobKind::Save | WikiJobKind::Apply));
        let busy = job.is_some();
        let scroll_id = if planning.is_some() { PROGRESS_SCROLL } else if previewing { PREVIEW_SCROLL } else { FORM_SCROLL };
        let handle = self.scroll_handle(scroll_id);
        if new_preview && previewing { handle.set_offset(point(px(0.0), px(0.0))); }
        let state = &self.wiki.knowledge;
        let error = state.error.as_ref().or(self.wiki.error.as_ref());
        let wizard_step = if previewing { 2 } else if planning.is_some() { 1 } else { 0 };
        let body = if let Some(slug) = &state.split_slug {
            self.render_split_preview(slug, planning, busy, cx)
                .when_some(error, |body, error| body.child(inline_error_bubble(resolve(error))))
        } else if let Some(job) = planning {
            stack().gap_3().py_3()
                .child(heading(ui_i18n::format(msg::PLAN_CONTEXT, &[
                    ("strategy", strategy_label(&state.draft.strategy)), ("depth", &state.draft.depth.to_string()),
                    ("model", &self.ai_settings.model),
                ])))
                .child(stack().rounded(px(ui_theme::RADIUS_MD)).border_1()
                    .border_color(rgb(ui_theme::FEEDBACK_INFO_BORDER)).bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .child(job.progress_panel(&self.wiki.pages, self.ui_language, self.progress_phase)))
                .child(render_planning_checklist(job.plan_step, job.done > 0))
                .child(caption(self.plan_target(&state.form_config())))
                .when(!cancelling, |body| body.child(caption(text(msg::PLANNING_HINT))))
        } else if let Some(preview) = preview {
            self.render_catalog_preview(preview, busy, cx)
        } else {
            self.render_plan_form(busy, cx)
        };
        let dirty = !split && state.form_config() != self.wiki.plan_config;
        let has_saved_in_db = state.saved
            || self.wiki.revision.as_ref().and_then(|r| r.data_version).is_some()
            || !self.wiki.catalog.nodes.is_empty();
        let mut footer = panel_footer();
        if !split && !busy && !previewing {
            let hint = if state.cancelled { msg::CANCELLED } else if dirty { msg::DIRTY }
                else if state.saved { msg::SAVED } else { msg::PREVIEW_FIRST };
            footer = footer.child(caption(text(hint)).flex_1().flex_basis(px(210.))
                .when(dirty, |line| line.text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT)))
                .when(!dirty && state.saved && error.is_none(), |line| line.text_color(rgb(ui_theme::FEEDBACK_SUCCESS_TEXT))));
        }
        if !busy && self.wiki.revision.is_none() && !self.wiki.loading {
            footer = footer.child(settings_command_button("wiki-plan-reload", text(msg::RELOAD), SettingsButtonTone::Secondary, true, cx)
                .on_click(cx.listener(|this, _, _, cx| { this.ensure_wiki_loaded(); cx.notify(); })));
        }
        let close = if planning.is_some() { msg::STOP_PLAN } else if split { msg::CLOSE }
            else if previewing { msg::RETURN_TO_FORM } else if dirty { messages::DIALOG_CANCEL } else { msg::CLOSE };
        let can_close = !writing && !cancelling;
        footer = footer.child(settings_command_button("wiki-plan-cancel", text(close), SettingsButtonTone::Quiet, can_close, cx)
            .tooltip(text(if can_close { close } else { msg::BUSY }))
            .on_click(cx.listener(|this, _, window, cx| this.close_plan_panel(window, cx))));
        if planning.is_some() {
            let working = if cancelling { msg::CANCELLING } else if split { msg::SPLIT_WORKING } else { msg::PLANNING };
            footer = footer.child(settings_command_button("wiki-plan-working", text(working),
                SettingsButtonTone::Primary, false, cx).loading(true).tooltip(text(msg::BUSY)));
        } else if let Some(slug) = &state.split_slug {
            let disabled = self.split_disabled_reason();
            let slug = slug.clone();
            let origin = state.split_origin.clone();
            let can_apply = previewing && !state.preview_entries.is_empty();
            let tone = if can_apply { SettingsButtonTone::Secondary } else { SettingsButtonTone::Primary };
            footer = footer.child(settings_command_button("wiki-split-retry", text(msg::RETRY), tone, disabled.is_none(), cx)
                .tooltip(text(disabled.unwrap_or(msg::SPLIT_HINT)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let state = &this.wiki.knowledge;
                    if !state.open || state.split_slug.as_ref() != Some(&slug) || state.split_origin != origin
                        || this.active_dialog.is_some() || this.split_disabled_reason().is_some() { return; }
                    if let Some(focus) = &state.panel_focus { window.focus(focus, cx); }
                    this.request_split_preview(slug.clone());
                    cx.notify();
                })));
            if let Some(preview) = preview.filter(|_| can_apply) {
                footer = footer.child(self.apply_plan_button(preview, false, true, cx));
            }
        } else if let Some(preview) = preview {
            if !state.preview_entries.is_empty() {
                let has_new_overview = preview.new_pages.iter().any(|p| p.kind == WikiPageKind::Overview);
                let first_plan = self.wiki.catalog.nodes.is_empty() && has_new_overview;
                // 首次规划时默认引导「应用目录并生成总览」作为主按钮，减少后续二次寻找生成入口。
                footer = footer.child(self.apply_plan_button(preview, false, !first_plan, cx));
                if has_new_overview {
                    footer = footer.child(self.apply_plan_button(preview, true, first_plan, cx));
                }
            }
        } else {
            let saving = own.is_some_and(|j| j.kind == WikiJobKind::Save);
            let save_unchanged = !dirty && has_saved_in_db && !saving;
            let save_disabled = self.plan_disabled_reason(false)
                .or(save_unchanged.then_some(msg::SAVE_UNCHANGED_HINT));
            let save_label = if saving { msg::SAVING } else if save_unchanged { msg::SAVE_DONE_BTN } else { msg::SAVE };
            footer = footer.child(settings_command_button("wiki-plan-save", text(save_label),
                SettingsButtonTone::Secondary, save_disabled.is_none(), cx)
                .loading(saving).tooltip(text(save_disabled.unwrap_or(msg::SAVE_HINT)))
                .on_click(cx.listener(|this, _, window, cx| this.submit_plan_form(false, window, cx))));
            let preview_disabled = self.plan_disabled_reason(true);
            let preview_label = if state.preview_failed && error.is_some() { msg::RETRY } else { msg::PREVIEW };
            footer = footer.child(settings_command_button("wiki-plan-request", text(preview_label),
                SettingsButtonTone::Primary, preview_disabled.is_none(), cx)
                .tooltip(text(preview_disabled.unwrap_or(msg::SEND_HINT)))
                .on_click(cx.listener(|this, _, window, cx| this.submit_plan_form(true, window, cx))));
        }
        panel_frame(&focus)
            .on_action(cx.listener(|this, _: &crate::TextSubmit, window, cx| {
                this.submit_plan_form(false, window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key != "escape" || this.active_dialog.is_some()
                    || this.wiki.knowledge.fields.as_ref().is_some_and(|f| f.composing(window, cx)) { return; }
                this.close_plan_panel(window, cx);
                cx.stop_propagation();
            }))
            .child(panel_header(if split { msg::SPLIT_TITLE } else if previewing { msg::PREVIEW_TITLE }
                    else if planning.is_some() { msg::PLANNING } else { msg::SETTINGS })
                .when(!split, |header| header.child(settings_command_button("wiki-plan-ai-settings", text(msg::AI_SETTINGS), SettingsButtonTone::Quiet, !busy, cx)
                    .tooltip(text(if busy { msg::BUSY } else { msg::AI_SETTINGS }))
                    .on_click(cx.listener(|this, _, _, cx| { this.open_wiki_ai_settings(); cx.notify(); })))))
            .when(!split, |panel| panel.child(render_plan_stepper(wizard_step)))
            .child(panel_content(scroll_id, handle, body, cx))
            .when_some(error.filter(|_| !split), |panel, error| panel.child(div().px_3().pt_2().child(inline_error_bubble(resolve(error)))))
            .when_some(job.filter(|_| planning.is_none()), |panel, job| panel.child(job.progress_panel(&self.wiki.pages, self.ui_language, self.progress_phase)))
            .child(footer).into_any_element()
    }

    fn apply_plan_button(&self, preview: &PlanPreview, generate: bool, primary: bool, cx: &mut Context<Self>) -> AnyElement {
        let split = preview.split_slug.is_some();
        let disabled = if split { self.split_disabled_reason() } else { self.plan_disabled_reason(true) };
        let plan_id = preview.plan_id.clone();
        let (id, label) = if split {
            ("wiki-split-apply", msg::SPLIT_CONFIRM)
        } else if generate {
            ("wiki-plan-overview", msg::APPLY_OVERVIEW)
        } else if !primary {
            ("wiki-plan-apply", msg::APPLY_ONLY)
        } else {
            ("wiki-plan-apply", msg::APPLY)
        };
        let tone = if primary { SettingsButtonTone::Primary } else { SettingsButtonTone::Secondary };
        let applying = !generate && self.active_wiki_job().is_some_and(|job| job.kind == WikiJobKind::Apply);
        settings_command_button(id, text(if applying { msg::APPLYING } else { label }), tone, disabled.is_none(), cx)
            .loading(applying).tooltip(text(disabled.unwrap_or(label)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.active_dialog.is_some() || this.plan_disabled_reason(true).is_some()
                    || (split && this.split_disabled_reason().is_some()) { return; }
                let wiki = &mut this.wiki;
                let Some(preview) = &mut wiki.plan_preview else { return };
                if preview.plan_id != plan_id || preview.split_slug != wiki.knowledge.split_slug { return; }
                if split {
                    if !wiki.knowledge.open || wiki.knowledge.preview_entries.is_empty() { return; }
                    wiki.knowledge.error = None;
                    wiki.error = None;
                    this.apply_wiki_plan(false);
                } else if let Err(err) = preview.select_spec_changes(&wiki.knowledge.selected_specs) {
                    this.wiki.knowledge.error = Some(wiki_error_text(err));
                } else {
                    this.wiki.knowledge.error = None;
                    this.apply_wiki_plan(generate);
                }
                cx.notify();
            })).into_any_element()
    }

    fn plan_target(&self, config: &PlanConfig) -> String {
        let scope = if config.restrict {
            if config.roots.is_empty() { text(msg::EMPTY_SCOPE).to_owned() } else { config.roots.join(", ") }
        } else { text(msg::ALLOWED_SCOPE).to_owned() };
        // 界面只展示服务来源，不回显原 URL 中的用户信息、路径或签名参数。
        let service = crate::wiki_view::generation::service_url(&self.ai_settings)
            .map(|url| url.origin().ascii_serialization()).unwrap_or_else(|| text(msg::UNAVAILABLE).to_owned());
        ui_i18n::format(msg::TARGET, &[("scope", &scope), ("commit", &self.wiki.head_commit_oid),
            ("service", &service), ("protocol", self.ai_settings.api_type.label()), ("model", &self.ai_settings.model)])
    }

    fn render_plan_form(&self, busy: bool, cx: &mut Context<Self>) -> Div {
        let state = &self.wiki.knowledge;
        let Some(fields) = &state.fields else { return div() };
        let config = state.form_config();
        let dirty = config != self.wiki.plan_config;
        let has_saved_in_db = state.saved
            || self.wiki.revision.as_ref().and_then(|r| r.data_version).is_some()
            || !self.wiki.catalog.nodes.is_empty();
        let depth = config.depth;
        let view = cx.weak_entity();
        let field_uid = fields.roots.truth.uid;
        let depth_menu = settings_command_button("wiki-plan-depth", ui_i18n::format(msg::LEVELS, &[("count", &depth.to_string())]),
            SettingsButtonTone::Secondary, !busy, cx).tooltip(text(if busy { msg::BUSY } else { msg::DEPTH }))
            .child(toolbar_icon_rotated(ToolbarIcon::ChevronRight, ui_theme::CONTENT_SECONDARY, 90.0))
            .dropdown_menu(move |mut menu, _, _| {
                for level in 1..=MAX_DEPTH {
                    let view = view.clone();
                    let label = ui_i18n::format(msg::LEVELS, &[("count", &level.to_string())]);
                    menu = menu.item(PopupMenuItem::new(label).checked(level == depth)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                if this.wiki.knowledge.fields.as_ref().is_some_and(|f| f.roots.truth.uid == field_uid) {
                                    this.wiki.knowledge.draft.depth = level;
                                    this.wiki.knowledge.saved = false;
                                    this.wiki.knowledge.error = None;
                                    cx.notify();
                                }
                            });
                        }));
                }
                menu
            });
        // 顶部状态概览卡：明确区分「当前已应用的目录」与「已保存的规划偏好」，避免点击保存后产生“保存无效”的困惑。
        let (status_badge, badge_bg, badge_fg) = if dirty {
            (msg::STATUS_BADGE_DIRTY, ui_theme::FEEDBACK_WARNING_BG, ui_theme::FEEDBACK_WARNING_TEXT)
        } else if has_saved_in_db {
            (msg::STATUS_BADGE_SAVED, ui_theme::FEEDBACK_SUCCESS_BG, ui_theme::FEEDBACK_SUCCESS_TEXT)
        } else {
            (msg::STATUS_BADGE_DEFAULT, ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY)
        };
        let applied_line = if self.wiki.catalog.strategy.is_empty() {
            text(msg::APPLIED_NONE_HINT).to_owned()
        } else {
            ui_i18n::format(msg::APPLIED_STRATEGY, &[("strategy", strategy_label(&self.wiki.catalog.strategy))])
        };
        let saved_line = ui_i18n::format(msg::SAVED_CONFIG_SUMMARY, &[
            ("strategy", strategy_label(&self.wiki.plan_config.strategy)),
            ("depth", &self.wiki.plan_config.depth.to_string()),
        ]);
        let status_card = stack().gap_1().p_3().rounded(px(ui_theme::RADIUS_MD))
            .border_1().border_color(rgb(ui_theme::BORDER_MUTED)).bg(rgb(ui_theme::WB_SECTION_HEADER))
            .child(div().flex().items_center().justify_between().flex_wrap().gap_2()
                .child(div().text_size(px(ui_theme::TYPE_BODY)).font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY)).child(saved_line))
                .child(pill_badge(text(status_badge), badge_bg, badge_fg)))
            .child(caption(applied_line));
        let mut form = stack().gap_3()
            .child(status_card)
            .child(heading(text(msg::DRAFT)))
            .child(div().max_w(px(300.0)).child(self.knowledge_strategy_menu(true, cx)))
            .child(caption(text(if config.strategy == "auto" { msg::AUTO_HINT } else { msg::SAVE_HINT })))
            .child(stack().child(heading(text(if config.strategy == "custom" { msg::REQUIRED } else { msg::INSTRUCTIONS })))
                .child(fields.instructions.render(busy)))
            .child(stack().child(heading(text(msg::ROOTS))).child(caption(text(msg::SCOPE_HINT)))
                .child(fields.roots.render(busy)))
            .child(div().flex().flex_wrap().items_center().gap_2().child(caption(text(msg::DEPTH))).child(depth_menu));
        type OptionField = fn(&mut PlanConfig) -> &mut bool;
        let options: [(&str, UiMessage, bool, OptionField); 5] = [
            ("restrict", msg::RESTRICT, config.restrict, |c| &mut c.restrict),
            ("overview", msg::OVERVIEW, config.show_overview, |c| &mut c.show_overview),
            ("common", msg::COMMON, config.include_common, |c| &mut c.include_common),
            ("tests", msg::TESTS, config.include_tests, |c| &mut c.include_tests),
            ("ops", msg::OPS, config.include_ops, |c| &mut c.include_ops),
        ];
        for (id, label, value, field) in options {
            form = form.child(div().flex().items_center().gap_2()
                .child(self.toggle_switch(format!("wiki-plan-{id}"), value, busy, move |this, next, _, _| {
                    *field(&mut this.wiki.knowledge.draft) = next;
                    this.wiki.knowledge.saved = false;
                    this.wiki.knowledge.error = None;
                }, cx).accessibility_label(text(label)).tooltip(text(if busy { msg::BUSY } else { label })))
                .child(caption(text(label)).flex_1()));
        }
        let target = self.plan_target(&config);
        form.child(heading(text(msg::ANALYSIS))).child(caption(target))
            .child(caption(text(msg::SEND_HINT)))
            .child(div().flex().child(settings_command_button("wiki-plan-prompt",
                text(if state.show_prompt { msg::HIDE_PROMPT } else { msg::VIEW_PROMPT }), SettingsButtonTone::Secondary, true, cx)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.wiki.knowledge.show_prompt = !this.wiki.knowledge.show_prompt;
                    cx.notify();
                }))))
            .when(state.show_prompt, |form| {
                let mut languages = TaskLanguages::new(self.ui_language, self.language_preferences.prompt);
                if let Some(language) = self.locked_wiki_language() { languages.output = language; }
                let builtin = khaslana::wiki::prompt::builtin_wiki_prompt("outline", languages.system);
                let writing = self.wiki_ai_preferences.compose("outline", &builtin);
                let rules = khaslana::wiki::planning::outline_contract(languages.system);
                form.child(stack().p_3().rounded(px(ui_theme::RADIUS_SM)).bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .child(caption(text(msg::LOCAL_HINT)))
                    .child(caption(format!("{writing}\n\n{rules}\n{}", languages.output_instruction())))
                    .when(!config.instructions.is_empty(), |content| content.child(caption(config.instructions.clone()))))
            })
            .when(!self.ai_settings.is_usable(), |form| form.child(notice(text(msg::NEED_AI))))
            .when(self.wiki.snapshot.is_none(), |form| form.child(notice(text(msg::INDEX_GAP))))
            .when(config.restrict && config.roots.is_empty(), |form| form.child(notice(text(msg::EMPTY_SCOPE))))
    }

    pub(in crate::wiki_view) fn render_knowledge_evidence(&self, page: &WikiPageRecord, cx: &mut Context<Self>) -> Div {
        let catalog = &self.wiki.catalog;
        let changed = catalog.changed_specs.contains(&page.slug);
        let review = catalog.review_required.contains(&page.slug);
        let pending = page.status == WikiPageStatus::Pending || page.markdown.is_empty();
        if !changed && !review && !pending { return div(); }
        let spec = catalog.specs.get(&page.slug);
        let mut details = stack().when(changed, |body| body.child(notice(text(msg::CHANGED_HINT))))
            .when(review, |body| body.child(notice(text(msg::REVIEW_HINT))));
        if let Some(spec) = spec {
            if !spec.summary.is_empty() && spec.summary != page.summary { details = details.child(caption(spec.summary.clone())); }
            // 待生成页的候选文件由正文区的待生成骨架卡统一可点击展示，避免上下重复堆叠纯文本。
            if !pending && !spec.evidence.is_empty() {
                details = details.child(caption(text(msg::CANDIDATES))).child(caption(spec.evidence.join("\n")));
            } else if pending && page.owned_files.is_empty() && spec.evidence.is_empty() {
                details = details.child(notice(text(msg::NO_EVIDENCE)));
            }
        }
        if (changed || review) && !pending {
            let slug = page.slug.clone();
            // 分支切换后允许显式重新规划，普通正文仍须同步分支才能重写。
            let disabled = self.plan_disabled_reason(true).or(self.wiki.branch_mismatch.as_ref().map(|_| msg::SYNC_REQUIRED));
            details = details.child(div().flex().child(settings_command_button("wiki-spec-rewrite", text(msg::REWRITE),
                SettingsButtonTone::Secondary, disabled.is_none(), cx).tooltip(text(disabled.unwrap_or(msg::REWRITE)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.wiki_start_single_page(slug.clone(), false);
                    cx.notify();
                }))));
        }
        details
    }
}

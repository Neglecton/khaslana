//! 目录字段随仓库或本次规划表单创建。沿用 ui/fields 的真值与原生编辑分工，
//! 不占用全局 FieldId，也不把上一轮已关闭的编辑宿主重绑到新草稿。

use super::*;
use crate::TextFieldState;
use gpui::{Entity, EntityInputHandler, Focusable};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};

pub(super) struct Field<E: 'static> {
    pub(super) truth: TextFieldState,
    editor: Entity<E>,
}

// Entity 只克隆句柄，不能要求底层编辑器也实现 Clone。
impl<E> Clone for Field<E> {
    fn clone(&self) -> Self { Self { truth: self.truth.clone(), editor: self.editor.clone() } }
}

impl<E> std::fmt::Debug for Field<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Field").field("uid", &self.truth.uid).finish()
    }
}

pub(super) type FilterField = Field<InputState>;
type Area = Field<TextareaState>;

#[derive(Clone, Debug)]
pub(super) struct PlanFields {
    pub(super) instructions: Area,
    pub(super) roots: Area,
}

impl Area {
    fn new(message: UiMessage, value: String, roots: bool, window: &mut Window, cx: &mut Context<RepositoryView>) -> Self {
        let mut truth = TextFieldState::localized(cx, message).with_value(value);
        let editor = cx.new(|cx| TextareaState::new(window, cx).placeholder(truth.placeholder.clone()));
        editor.update(cx, |input, cx| {
            input.set_value(truth.value.clone(), window, cx);
            input.set_selected_range(truth.caret..truth.caret, cx);
        });
        truth.focus = Focusable::focus_handle(editor.read(cx), cx);
        let uid = truth.uid;
        cx.subscribe_in(&editor, window, move |this, entity, event: &InputEvent, _, cx| {
            if !matches!(event, InputEvent::Change) || !this.wiki.knowledge.open || this.wiki.plan_preview.is_some() { return; }
            let Some(fields) = &mut this.wiki.knowledge.fields else { return };
            let field = if roots { &mut fields.roots } else { &mut fields.instructions };
            if field.truth.uid != uid { return; }
            field.truth.set_value(entity.read(cx).value().to_string());
            this.wiki.knowledge.saved = false;
            this.wiki.knowledge.error = None;
            cx.notify();
        }).detach();
        Self { truth, editor }
    }

    fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<RepositoryView>) {
        let placeholder = self.truth.displayed_placeholder();
        if self.truth.placeholder != placeholder && !self.composing(window, cx) {
            self.editor.update(cx, |state, cx| state.set_placeholder(placeholder.clone(), window, cx));
            self.truth.placeholder = placeholder;
        }
    }

    fn composing(&self, window: &mut Window, cx: &mut Context<RepositoryView>) -> bool {
        self.editor.update(cx, |state, cx| state.marked_text_range(window, cx).is_some())
    }

    pub(super) fn render(&self, disabled: bool) -> AnyElement {
        Textarea::new(&self.editor).aria_label(self.truth.displayed_placeholder())
            .h(px(92.0)).text_size(px(ui_theme::TYPE_BODY))
            .rounded(px(ui_theme::RADIUS_SM)).border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(if disabled { ui_theme::SURFACE_SUNKEN } else { ui_theme::WB_INPUT_SURFACE }))
            .disabled(disabled).into_any_element()
    }
}

impl PlanFields {
    pub(super) fn composing(&self, window: &mut Window, cx: &mut Context<RepositoryView>) -> bool {
        self.instructions.composing(window, cx) || self.roots.composing(window, cx)
    }
}

pub(super) fn parse_roots(value: &str) -> Vec<String> {
    let mut unique = HashSet::new();
    value.lines().map(str::trim).filter(|line| !line.is_empty()).map(|line| {
        // 支持从资源管理器粘贴的相对路径。绝对路径、上级目录和单独的斜线要保留给校验拒绝。
        let path = line.replace('\\', "/");
        let path = path.strip_prefix("./").unwrap_or(&path).trim_end_matches('/');
        if path.is_empty() { line.to_owned() } else { path.to_owned() }
    }).filter(|path| unique.insert(path.clone())).collect()
}

impl KnowledgeState {
    pub(super) fn form_config(&self) -> PlanConfig {
        let mut config = self.draft.clone();
        if let Some(fields) = &self.fields {
            config.instructions = fields.instructions.truth.value.clone();
            config.roots = parse_roots(&fields.roots.truth.value);
        }
        config
    }

    pub(super) fn ensure_fields(&mut self, window: &mut Window, cx: &mut Context<RepositoryView>) {
        let fields = self.fields.get_or_insert_with(|| PlanFields {
            instructions: Area::new(msg::INSTRUCTIONS_HINT, self.draft.instructions.clone(), false, window, cx),
            roots: Area::new(msg::ROOTS_HINT, self.draft.roots.join("\n"), true, window, cx),
        });
        fields.instructions.sync_placeholder(window, cx);
        fields.roots.sync_placeholder(window, cx);
    }
}

impl RepositoryView {
    pub(crate) fn wiki_knowledge_field_focused(&self, window: &Window) -> bool {
        if self.main_mode != MainMode::Wiki || self.wiki.plan_preview.is_some() { return false; }
        let state = &self.wiki.knowledge;
        if state.open {
            state.fields.as_ref().is_some_and(|fields| fields.instructions.truth.focus.is_focused(window)
                || fields.roots.truth.focus.is_focused(window))
        } else {
            self.wiki.left_tab == WikiLeftTab::Outline && state.filter.as_ref().is_some_and(|f| f.truth.focus.is_focused(window))
        }
    }

    pub(in crate::wiki_view) fn ensure_knowledge_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_knowledge_tree(window, cx);
        if let Some(field) = &mut self.wiki.knowledge.filter {
            // 返回历史时只回填不同的真值。组合输入过程中 Kit 文本暂时领先，不能覆盖。
            if field.editor.read(cx).value().as_ref() != field.truth.value.as_str() {
                field.editor.update(cx, |state, cx| {
                    if state.marked_text_range(window, cx).is_none() {
                        state.set_value(field.truth.value.clone(), window, cx);
                    }
                });
            }
            let placeholder = field.truth.displayed_placeholder();
            if placeholder != field.truth.placeholder && field.editor.update(cx, |state, cx| {
                if state.marked_text_range(window, cx).is_some() { return false; }
                state.set_placeholder(placeholder.clone(), window, cx);
                true
            }) {
                field.truth.placeholder = placeholder;
                self.filter_changed();
            }
            return;
        }
        let mut truth = TextFieldState::localized(cx, msg::FILTER);
        let editor = cx.new(|cx| InputState::new(window, cx).placeholder(truth.placeholder.clone()));
        truth.focus = Focusable::focus_handle(editor.read(cx), cx);
        let uid = truth.uid;
        cx.subscribe_in(&editor, window, move |this, entity, event: &InputEvent, window, cx| {
            let Some(field) = &mut this.wiki.knowledge.filter else { return };
            if field.truth.uid != uid { return; }
            match event {
                InputEvent::Change => {
                    field.truth.set_value(entity.read(cx).value().to_string());
                    this.filter_changed();
                }
                InputEvent::PressEnter { .. } if !entity.update(cx, |state, cx| state.marked_text_range(window, cx).is_some()) => {
                    this.focus_knowledge_results(window, cx);
                }
                _ => return,
            }
            cx.notify();
        }).detach();
        self.wiki.knowledge.filter = Some(Field { truth, editor });
    }

    pub(super) fn clear_knowledge_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(field) = &mut self.wiki.knowledge.filter {
            field.truth.set_value(String::new());
            field.editor.update(cx, |input, cx| input.set_value("", window, cx));
            self.filter_changed();
        }
    }

    pub(super) fn render_knowledge_filter(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(field) = &self.wiki.knowledge.filter else { return div().into_any_element() };
        div().w_full().min_w(px(0.0)).capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
            let Some(field) = &this.wiki.knowledge.filter else { return };
            if event.keystroke.key != "escape" || field.truth.value.is_empty()
                || field.editor.update(cx, |input, cx| input.marked_text_range(window, cx).is_some()) { return; }
            this.clear_knowledge_query(window, cx);
            cx.stop_propagation();
            cx.notify();
        })).child(Input::new(&field.editor).aria_label(text(msg::FILTER))
            .h(px(28.0)).text_size(px(ui_theme::TYPE_BODY)).cleanable(true))
            .into_any_element()
    }
}

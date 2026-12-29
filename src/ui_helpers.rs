// 本文件包含通用渲染辅助函数，其中部分 helper 为预留或过渡用途，可能暂未被调用。
#![allow(dead_code)]

#[path = "ui_resources/ui_helpers_messages.rs"]
mod messages;



use std::ops::Range;
use std::rc::Rc;

use gpui::{
    Bounds, Context, Div, HighlightStyle, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollHandle, SharedString, Stateful, StyledText,
    UniformListScrollHandle, Window, canvas, div, fill, point, prelude::*, px,
};
use khaslana::syntax::SyntaxSpan;
use khaslana::{ChangeState, DiffLineKind, DiffScope, FileDiff};

use crate::ui::components as ui_components;
use crate::ui::theme::{rgb, rgba};
use crate::{DiffHeaderTarget, RepositoryView, ui::theme as ui_theme};

// COLOR_* 别名仅限本文件底层 helper 内部过渡使用（AGENTS.md：不得作为
// 新 UI 代码的导入来源），因此是私有 use 而非 pub(crate) re-export。
// 别名来源已随视觉 token 统一迁移到 WB_*/CONTENT_*/STATE_* 新语义色。
use crate::ui::theme::BORDER_MUTED as COLOR_BORDER;
use crate::ui::theme::CONTENT_SECONDARY as COLOR_TEXT_FAINT;
use crate::ui::theme::CONTENT_SECONDARY as COLOR_TEXT_MUTED;
use crate::ui::theme::STATE_HOVER as COLOR_BLUE_SOFT;
use crate::ui::theme::WB_PANEL as COLOR_HEADER_BG;
use crate::ui::theme::WB_PANEL as COLOR_SURFACE;
const SCROLLBAR_THICKNESS: f32 = 8.0;
const SCROLLBAR_MARGIN: f32 = 2.0;
const SCROLLBAR_MIN_THUMB: f32 = 28.0;
const REPO_TAB_SCROLL_ID: &str = "repo-tab-bar-scroll";
const REPO_TAB_SCROLLBAR_Y_OFFSET: f32 = 4.0;
const REPO_TAB_SCROLLBAR_THICKNESS: f32 = 5.0;
pub(crate) const DIFF_ROW_HEIGHT: f32 = 22.0;
pub(crate) const NAV_ROW_HEIGHT: f32 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollbarAxis {
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScrollbarMode {
    Vertical,
    Horizontal,
    Both,
}

impl ScrollbarMode {
    fn has_vertical(self) -> bool {
        matches!(self, Self::Vertical | Self::Both)
    }

    fn has_horizontal(self) -> bool {
        matches!(self, Self::Horizontal | Self::Both)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScrollbarDragState {
    pub(crate) scroll_id: SharedString,
    pub(crate) overlay_key: Option<crate::OverlayFocusKey>,
    pub(crate) axis: ScrollbarAxis,
    pub(crate) start_position: Point<Pixels>,
    pub(crate) start_offset: Point<Pixels>,
    pub(crate) track_len: f32,
    pub(crate) thumb_len: f32,
    pub(crate) max_offset: f32,
}

#[derive(Clone, Copy, Debug)]
struct ScrollbarGeometry {
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    track_len: f32,
    thumb_len: f32,
    max_offset: f32,
}

/// 内层只消费能够改变纵向偏移的事件；到方向边界后才交给祖先。
/// 事件不可改写，跨边界的本次余量舍弃，下次事件再链到外层，避免双重滚动。
fn nested_vertical_offset(offset: Pixels, max: Pixels, delta: Pixels) -> Option<Pixels> {
    if max <= px(0.0) || delta == px(0.0) {
        return None;
    }
    let current = offset.clamp(-max, px(0.0));
    let next = (current + delta).clamp(-max, px(0.0));
    (next != current).then_some(next)
}

pub(crate) fn nested_vertical_scroll(content: impl IntoElement, handle: ScrollHandle) -> Div {
    div().relative().size_full().child(content).child(
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                // 子画布后注册，在 Bubble 中先于内容 div 的默认滚动监听执行。
                let line_height = window.line_height();
                window.on_mouse_event(move |event: &gpui::ScrollWheelEvent, phase, window, cx| {
                    if phase != gpui::DispatchPhase::Bubble || !hitbox.should_handle_scroll(window) {
                        return;
                    }
                    let delta = event.delta.pixel_delta(line_height);
                    if let Some(y) = nested_vertical_offset(handle.offset().y, handle.max_offset().y, delta.y) {
                        handle.set_offset(point(handle.offset().x, y));
                        cx.stop_propagation();
                        window.refresh();
                    }
                });
            },
        ).absolute().inset_0(),
    )
}

pub(crate) fn scrollable_frame_when(
    scroll_id: &'static str,
    mode: ScrollbarMode,
    content: gpui::AnyElement,
    handle: ScrollHandle,
    content_present: bool,
    _cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    scrollable_frame_base(scroll_id, mode, content, handle, true, content_present, _cx)
}

pub(crate) fn scrollable_frame_intrinsic(
    scroll_id: &'static str,
    mode: ScrollbarMode,
    content: gpui::AnyElement,
    handle: ScrollHandle,
    _cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    scrollable_frame_base(scroll_id, mode, content, handle, false, true, _cx)
}

pub(crate) fn scrollable_uniform_frame(
    scroll_id: &'static str,
    mode: ScrollbarMode,
    content: gpui::AnyElement,
    handle: UniformListScrollHandle,
    content_present: bool,
    _cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    let base_handle = handle.0.borrow().base_handle.clone();
    scrollable_frame_base(
        scroll_id,
        mode,
        content,
        base_handle,
        true,
        content_present,
        _cx,
    )
}

fn scrollable_frame_base(
    scroll_id: &'static str,
    mode: ScrollbarMode,
    content: gpui::AnyElement,
    handle: ScrollHandle,
    fill_parent: bool,
    content_present: bool,
    _cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    let entity = _cx.entity();
    let scroll_id = SharedString::from(scroll_id);
    div()
        .relative()
        .flex()
        .flex_col()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .when(fill_parent, |this| this.flex_1())
        .when(!fill_parent, |this| this.flex_none())
        .child(content)
        .child(
            canvas(
                |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
                move |bounds, hitbox, window, _cx| {
                    if !content_present {
                        handle.set_offset(Point::default());
                        let should_clear_drag = entity
                            .read(_cx)
                            .scrollbar_drag
                            .as_ref()
                            .is_some_and(|drag| drag.scroll_id == scroll_id);
                        if should_clear_drag {
                            entity.update(_cx, |this, cx| {
                                this.scrollbar_drag = None;
                                cx.notify();
                            });
                        }
                        return;
                    }

                    let active_axis = entity
                        .read(_cx)
                        .scrollbar_drag
                        .as_ref()
                        .filter(|drag| drag.scroll_id == scroll_id)
                        .map(|drag| drag.axis);
                    paint_scrollbars(&handle, &scroll_id, mode, bounds, active_axis, window);

                    register_scrollbar_mouse_down(
                        entity.clone(),
                        scroll_id.clone(),
                        axis_handles_for_mode(mode, &handle),
                        bounds,
                        hitbox,
                        window,
                    );
                    register_scrollbar_mouse_move(
                        entity.clone(),
                        scroll_id.clone(),
                        axis_handles_for_mode(mode, &handle),
                        window,
                    );
                    register_scrollbar_mouse_up(entity.clone(), window);
                },
            )
            .absolute()
            .top(px(0.0))
            .left(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0)),
        )
}

/// 滚动条各轴对应的滚动句柄。单 handle 的 Both 模式要求横纵滚动发生在同一
/// 容器；表格类布局（冻结列、表头横滚同步）横纵分属不同容器，需要为每轴
/// 提供独立 handle，注册与绘制按轴取用。
type AxisHandles = Rc<[(ScrollbarAxis, ScrollHandle)]>;

fn axis_handles_for_mode(mode: ScrollbarMode, handle: &ScrollHandle) -> AxisHandles {
    let mut handles = Vec::new();
    if mode.has_vertical() {
        handles.push((ScrollbarAxis::Vertical, handle.clone()));
    }
    if mode.has_horizontal() {
        handles.push((ScrollbarAxis::Horizontal, handle.clone()));
    }
    Rc::from(handles)
}

/// 表格型双轴滚动的滚动条画布：纵轴与横轴使用各自独立的 ScrollHandle。
/// 画布铺满宿主容器，滚动条因此固定在可视边缘，不随内容滚动；调用方负责
/// 保证纵轴容器的视口高度与横轴容器的视口宽度可从 handle 几何正确推出。
pub(crate) fn table_scrollbar_overlay(
    entity: gpui::Entity<RepositoryView>,
    scroll_id: &'static str,
    vertical: ScrollHandle,
    horizontal: ScrollHandle,
    content_present: bool,
) -> gpui::AnyElement {
    let scroll_id = SharedString::from(scroll_id);
    let axis_handles: AxisHandles = Rc::from(vec![
        (ScrollbarAxis::Vertical, vertical),
        (ScrollbarAxis::Horizontal, horizontal),
    ]);
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |bounds, hitbox, window, cx| {
            if !content_present {
                return;
            }
            let active_axis = entity
                .read(cx)
                .scrollbar_drag
                .as_ref()
                .filter(|drag| drag.scroll_id == scroll_id)
                .map(|drag| drag.axis);
            for (axis, handle) in axis_handles.iter() {
                if let Some(geometry) = scrollbar_geometry(handle, &scroll_id, bounds, *axis) {
                    paint_scrollbar_axis(&geometry, *axis, active_axis, window);
                }
            }
            register_scrollbar_mouse_down(
                entity.clone(),
                scroll_id.clone(),
                axis_handles.clone(),
                bounds,
                hitbox,
                window,
            );
            register_scrollbar_mouse_move(entity.clone(), scroll_id.clone(), axis_handles.clone(), window);
            register_scrollbar_mouse_up(entity, window);
        },
    )
    .absolute()
    .top(px(0.0))
    .left(px(0.0))
    .right(px(0.0))
    .bottom(px(0.0))
    .into_any_element()
}

fn paint_scrollbars(
    handle: &ScrollHandle,
    scroll_id: &SharedString,
    mode: ScrollbarMode,
    bounds: Bounds<Pixels>,
    active_axis: Option<ScrollbarAxis>,
    window: &mut Window,
) {
    if mode.has_vertical()
        && let Some(geometry) =
            scrollbar_geometry(handle, scroll_id, bounds, ScrollbarAxis::Vertical)
    {
        paint_scrollbar_axis(&geometry, ScrollbarAxis::Vertical, active_axis, window);
    }

    if mode.has_horizontal()
        && let Some(geometry) =
            scrollbar_geometry(handle, scroll_id, bounds, ScrollbarAxis::Horizontal)
    {
        paint_scrollbar_axis(&geometry, ScrollbarAxis::Horizontal, active_axis, window);
    }
}

fn paint_scrollbar_axis(
    geometry: &ScrollbarGeometry,
    axis: ScrollbarAxis,
    active_axis: Option<ScrollbarAxis>,
    window: &mut Window,
) {
    window.paint_quad(fill(geometry.track, rgba(ui_theme::SCROLLBAR_TRACK)).corner_radii(px(4.0)));
    let thumb_color = if active_axis == Some(axis) {
        ui_theme::SCROLLBAR_THUMB_ACTIVE
    } else {
        ui_theme::SCROLLBAR_THUMB
    };
    window.paint_quad(fill(geometry.thumb, rgba(thumb_color)).corner_radii(px(4.0)));
}

pub(crate) fn pointer_drag_should_end(
    started_in: &Option<crate::OverlayFocusKey>,
    current: &Option<crate::OverlayFocusKey>,
    dragging: bool,
) -> bool {
    !dragging || started_in != current
}

pub(crate) fn pointer_drag_can_start(
    phase: gpui::DispatchPhase, hovered: bool, button: MouseButton,
) -> bool {
    phase == gpui::DispatchPhase::Bubble && hovered && button == MouseButton::Left
}

fn register_scrollbar_mouse_down(
    entity: gpui::Entity<RepositoryView>,
    scroll_id: SharedString,
    axis_handles: AxisHandles,
    bounds: Bounds<Pixels>,
    hitbox: gpui::Hitbox,
    window: &mut Window,
) {
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if !pointer_drag_can_start(phase, hitbox.is_hovered(window), event.button) {
            return;
        }

        let axis_and_geometry = axis_handles
            .iter()
            .filter_map(|(axis, handle)| {
                scrollbar_geometry(handle, &scroll_id, bounds, *axis)
                    .map(|geometry| (*axis, handle.clone(), geometry))
            })
            .find(|(_, _, geometry)| geometry.track.contains(&event.position));

        let Some((axis, handle, geometry)) = axis_and_geometry else {
            return;
        };

        cx.stop_propagation();
        if geometry.thumb.contains(&event.position) {
            let start_position = event.position;
            let start_offset = handle.offset();
            entity.update(cx, |this, cx| {
                this.close_popup_menus();
                this.scrollbar_drag = Some(ScrollbarDragState {
                    scroll_id: scroll_id.clone(),
                    overlay_key: this.pointer_overlay_key(),
                    axis,
                    start_position,
                    start_offset,
                    track_len: geometry.track_len,
                    thumb_len: geometry.thumb_len,
                    max_offset: geometry.max_offset,
                });
                cx.notify();
            });
        } else {
            page_scroll(&handle, axis, &geometry, event.position);
            entity.update(cx, |this, cx| {
                this.close_popup_menus();
                cx.notify();
            });
        }
    });
}

fn register_scrollbar_mouse_move(
    entity: gpui::Entity<RepositoryView>,
    scroll_id: SharedString,
    axis_handles: AxisHandles,
    window: &mut Window,
) {
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        // Capture 保证移出轨道仍能收尾；只允许当前浮层拥有的已开始拖拽更新。
        if phase != gpui::DispatchPhase::Capture {
            return;
        }
        let drag = entity.read(cx).scrollbar_drag.clone();
        let Some(drag) = drag else {
            return;
        };
        if drag.scroll_id != scroll_id {
            return;
        }
        if pointer_drag_should_end(&drag.overlay_key, &entity.read(cx).pointer_overlay_key(), event.dragging()) {
            entity.update(cx, |this, cx| {
                this.scrollbar_drag = None;
                cx.notify();
            });
            return;
        }

        let Some((_, handle)) = axis_handles
            .iter()
            .find(|(axis, _)| *axis == drag.axis)
            .map(|(axis, handle)| (*axis, handle.clone()))
        else {
            return;
        };

        cx.stop_propagation();
        apply_scrollbar_drag(&handle, &drag, event.position);
        entity.update(cx, |_this, cx| cx.notify());
    });
}

fn register_scrollbar_mouse_up(entity: gpui::Entity<RepositoryView>, window: &mut Window) {
    window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
        if entity.read(cx).scrollbar_drag.is_none() {
            return;
        }

        entity.update(cx, |this, cx| {
            this.scrollbar_drag = None;
            cx.notify();
        });
    });
}

fn scrollbar_geometry(
    handle: &ScrollHandle,
    scroll_id: &SharedString,
    bounds: Bounds<Pixels>,
    axis: ScrollbarAxis,
) -> Option<ScrollbarGeometry> {
    let max_offset = handle.max_offset();
    let scroll_offset = handle.offset();
    let margin = SCROLLBAR_MARGIN;
    let thickness = SCROLLBAR_THICKNESS;
    let reserve_horizontal = f32::from(max_offset.x) > 1.0;
    let reserve_vertical = f32::from(max_offset.y) > 1.0;

    let (viewport_len, max_offset, current_offset, track) = match axis {
        ScrollbarAxis::Vertical => {
            let max_offset: f32 = max_offset.y.into();
            if max_offset <= 1.0 {
                return None;
            }
            let track = Bounds::from_corners(
                point(
                    bounds.origin.x + bounds.size.width - px(thickness + margin),
                    bounds.origin.y + px(margin),
                ),
                point(
                    bounds.origin.x + bounds.size.width - px(margin),
                    bounds.origin.y + bounds.size.height
                        - px(margin
                            + if reserve_horizontal {
                                thickness + margin
                            } else {
                                0.0
                            }),
                ),
            );
            (
                f32::from(bounds.size.height),
                max_offset,
                -f32::from(scroll_offset.y),
                track,
            )
        }
        ScrollbarAxis::Horizontal => {
            let max_offset: f32 = max_offset.x.into();
            if max_offset <= 1.0 {
                return None;
            }
            let is_repo_tab_scroll = scroll_id.as_ref() == REPO_TAB_SCROLL_ID;
            let y_offset = is_repo_tab_scroll
                .then_some(REPO_TAB_SCROLLBAR_Y_OFFSET)
                .unwrap_or_default();
            let horizontal_thickness = if is_repo_tab_scroll {
                REPO_TAB_SCROLLBAR_THICKNESS
            } else {
                thickness
            };
            let bottom_margin = (margin - y_offset).max(0.0);
            let track = Bounds::from_corners(
                point(
                    bounds.origin.x + px(margin),
                    bounds.origin.y + bounds.size.height - px(horizontal_thickness + bottom_margin),
                ),
                point(
                    bounds.origin.x + bounds.size.width
                        - px(margin
                            + if reserve_vertical {
                                thickness + margin
                            } else {
                                0.0
                            }),
                    bounds.origin.y + bounds.size.height - px(bottom_margin),
                ),
            );
            (
                f32::from(bounds.size.width),
                max_offset,
                -f32::from(scroll_offset.x),
                track,
            )
        }
    };

    let track_len = match axis {
        ScrollbarAxis::Vertical => f32::from(track.size.height),
        ScrollbarAxis::Horizontal => f32::from(track.size.width),
    };
    if track_len <= SCROLLBAR_MIN_THUMB {
        return None;
    }

    let content_len = viewport_len + max_offset;
    let thumb_len = (viewport_len / content_len * track_len).clamp(SCROLLBAR_MIN_THUMB, track_len);
    let travel = (track_len - thumb_len).max(1.0);
    let thumb_pos = (current_offset / max_offset).clamp(0.0, 1.0) * travel;

    let thumb = match axis {
        ScrollbarAxis::Vertical => Bounds::from_corners(
            point(track.origin.x, track.origin.y + px(thumb_pos)),
            point(
                track.origin.x + track.size.width,
                track.origin.y + px(thumb_pos + thumb_len),
            ),
        ),
        ScrollbarAxis::Horizontal => Bounds::from_corners(
            point(track.origin.x + px(thumb_pos), track.origin.y),
            point(
                track.origin.x + px(thumb_pos + thumb_len),
                track.origin.y + track.size.height,
            ),
        ),
    };

    Some(ScrollbarGeometry {
        track,
        thumb,
        track_len,
        thumb_len,
        max_offset,
    })
}

fn page_scroll(
    handle: &ScrollHandle,
    axis: ScrollbarAxis,
    geometry: &ScrollbarGeometry,
    position: Point<Pixels>,
) {
    let offset = handle.offset();
    let page = match axis {
        ScrollbarAxis::Vertical => f32::from(handle.bounds().size.height) * 0.85,
        ScrollbarAxis::Horizontal => f32::from(handle.bounds().size.width) * 0.85,
    };

    let before_thumb = match axis {
        ScrollbarAxis::Vertical => position.y < geometry.thumb.origin.y,
        ScrollbarAxis::Horizontal => position.x < geometry.thumb.origin.x,
    };
    let delta = if before_thumb { page } else { -page };
    set_axis_offset(handle, axis, offset, delta, geometry.max_offset);
}

fn apply_scrollbar_drag(handle: &ScrollHandle, drag: &ScrollbarDragState, position: Point<Pixels>) {
    let movement = match drag.axis {
        ScrollbarAxis::Vertical => f32::from(position.y - drag.start_position.y),
        ScrollbarAxis::Horizontal => f32::from(position.x - drag.start_position.x),
    };
    let travel = (drag.track_len - drag.thumb_len).max(1.0);
    let content_delta = -(movement / travel * drag.max_offset);
    set_axis_offset(
        handle,
        drag.axis,
        drag.start_offset,
        content_delta,
        drag.max_offset,
    );
}

fn set_axis_offset(
    handle: &ScrollHandle,
    axis: ScrollbarAxis,
    start_offset: Point<Pixels>,
    delta: f32,
    max_offset: f32,
) {
    let mut offset = start_offset;
    match axis {
        ScrollbarAxis::Vertical => {
            let next = (f32::from(offset.y) + delta).clamp(-max_offset, 0.0);
            offset.y = px(next);
        }
        ScrollbarAxis::Horizontal => {
            let next = (f32::from(offset.x) + delta).clamp(-max_offset, 0.0);
            offset.x = px(next);
        }
    }
    handle.set_offset(offset);
}

/// 区块标题行 —— 统一走悬浮工作台的分组底色样式（无贯穿分割线），
/// 见 `ui::components::PanelSectionHeader`。历史页/图谱页等列表列使用。
pub(crate) fn section_header(label: impl Into<SharedString>) -> impl IntoElement {
    ui_components::PanelSectionHeader::new(label).build()
}

pub(crate) fn section_header_action(
    label: impl Into<SharedString>,
    action: Option<gpui::AnyElement>,
) -> impl IntoElement {
    ui_components::PanelSectionHeader::new(label)
        .actions(action)
        .build()
}

pub(crate) fn history_scope_button(
    label: &'static str,
    selected: bool,
    action: impl Fn(&mut RepositoryView) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .id(format!("history-scope-{label}"))
        .flex_none()
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(if selected {
            rgb(ui_theme::STATE_HOVER)
        } else {
            rgb(COLOR_BORDER)
        })
        .bg(if selected {
            rgb(ui_theme::STATE_HOVER)
        } else {
            rgb(ui_theme::WB_PANEL)
        })
        .text_size(px(11.0))
        .text_color(if selected {
            rgb(ui_theme::PRIMARY)
        } else {
            rgb(ui_theme::CONTENT_SECONDARY)
        })
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            action(this);
            cx.notify();
        }))
        .child(label)
}

/// hunk 分隔行右侧的整块暂存/取消暂存按钮（紧凑版）。
///
/// 行高受 `DIFF_ROW_HEIGHT`（22px）硬约束：去掉边框、压缩内边距，
/// 保证按钮整体高度不超过 hunk 分隔行本身，不撑高也不溢出行高。
pub(crate) fn diff_hunk_action_button(
    hunk_index: usize,
    label: &'static str,
    action: impl Fn(&mut RepositoryView) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .id(format!("diff-hunk-stage-{hunk_index}"))
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(ui_theme::RADIUS_XS))
        .bg(rgb(ui_theme::SURFACE_SUNKEN))
        .text_size(px(11.0))
        .text_color(rgb(ui_theme::PRIMARY))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _event, _window, cx| {
            action(this);
            cx.notify();
        }))
        .child(label)
}

/// hunk 分隔行右侧的整块丢弃按钮（紧凑危险样式，与暂存块按钮同高不撑行）。
pub(crate) fn diff_hunk_danger_action_button(
    hunk_index: usize,
    label: &'static str,
    action: impl Fn(&mut RepositoryView) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .id(format!("diff-hunk-discard-{hunk_index}"))
        .flex_none()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(ui_theme::RADIUS_XS))
        .bg(rgb(ui_theme::SURFACE_SUNKEN))
        .text_size(px(11.0))
        .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::FEEDBACK_ERROR_BG)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _event, _window, cx| {
            action(this);
            cx.notify();
        }))
        .child(label)
}

pub(crate) fn nav_list(
    owner: &RepositoryView,
    id: &'static str,
    rows: Vec<gpui::AnyElement>,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    let handle = owner.scroll_handle(id);
    let content_present = !rows.is_empty();
    let content = div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(2.0))
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_y_scroll()
        .track_scroll(&handle)
        .children(rows)
        .into_any_element();

    scrollable_frame_when(
        id,
        ScrollbarMode::Vertical,
        content,
        handle,
        content_present,
        cx,
    )
}

pub(crate) fn nav_row(
    id: impl Into<SharedString>,
    selected: bool,
    emphasized: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .h(px(NAV_ROW_HEIGHT))
        .min_h(px(NAV_ROW_HEIGHT))
        .items_center()
        .justify_between()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_sm()
        .cursor_pointer()
        .bg(if selected {
            rgb(ui_theme::STATE_HOVER)
        } else if emphasized {
            rgb(ui_theme::STATE_HOVER)
        } else {
            rgb(ui_theme::WB_PANEL)
        })
        .border_1()
        .border_color(if selected {
            rgb(ui_theme::PRIMARY)
        } else if emphasized {
            rgb(ui_theme::PRIMARY)
        } else {
            rgb(COLOR_BORDER)
        })
}

/// 列表内空状态/加载提示行 —— 统一走悬浮工作台的弱化提示样式
/// （无卡片框、无边框，见 `ui::components::panel_empty_row`）。
/// 行高保持 `NAV_ROW_HEIGHT`，虚拟列表的占位行行为不变。
pub(crate) fn placeholder_row(text: &'static str) -> impl IntoElement {
    ui_components::panel_empty_row(text, NAV_ROW_HEIGHT, ui_components::PlaceholderAlign::Start)
}

/// 把字节数格式化为人类可读大小（1024 进制）：`512 B`、`1 KB`、`1.5 KB`、`1.2 MB`。
/// 一位小数，整数时不带 `.0`。
pub(crate) fn format_byte_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    // 整数不带小数位，其余保留一位
    let text = if (value - value.round()).abs() < f64::EPSILON {
        format!("{}", value.round() as u64)
    } else {
        format!("{value:.1}")
    };
    format!("{text} {}", UNITS[unit])
}

/// 差异区域选中二进制文件时的居中信息占位卡片：
/// 说明无法以文本展示差异，并按新增/删除/修改给出文件大小信息（若可用）。
pub(crate) fn binary_diff_placeholder(diff: &FileDiff) -> impl IntoElement + use<> {
    let size_label = match (diff.old_size, diff.new_size) {
        (None, Some(new_size)) => khaslana::ui_i18n::format(messages::NEW_FILE_NEW_SIZE, &[("new_size", &(format_byte_size(new_size)).to_string())]),
        (Some(old_size), None) => khaslana::ui_i18n::format(messages::DELETED_ORIGINAL_SIZE_OLD_SIZE, &[("old_size", &(format_byte_size(old_size)).to_string())]),
        (Some(old_size), Some(new_size)) if old_size == new_size => {
            khaslana::ui_i18n::format(messages::SIZE_NEW_SIZE, &[("new_size", &(format_byte_size(new_size)).to_string())])
        }
        (Some(old_size), Some(new_size)) => format!(
            "{} → {}",
            format_byte_size(old_size),
            format_byte_size(new_size)
        ),
        (None, None) => String::new(),
    };
    div()
        .id("binary-diff-placeholder")
        .flex()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .items_center()
        .justify_center()
        .p_4()
        // 与逐行差异共用差异正文底色，占位不额外浮起。
        .bg(rgb(ui_theme::WB_DIFF_SURFACE))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .px_8()
                .py_5()
                .rounded_sm()
                .border_1()
                .border_color(rgb(ui_theme::BORDER_MUTED))
                .bg(rgb(ui_theme::SURFACE_SUNKEN))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        .child(khaslana::ui_i18n::text(messages::BINARY_FILE)),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::CANNOT_DISPLAY_DIFFERENCES_AS_TEXT)),
                )
                .when(!size_label.is_empty(), |this| {
                    this.child(
                        div()
                            .text_size(px(12.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .child(size_label),
                    )
                }),
        )
}

pub(crate) fn commit_time_label(seconds: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, 0)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| khaslana::ui_i18n::text(messages::UNKNOWN_TIME).to_string())
}

pub(crate) fn author_avatar(author: &str) -> impl IntoElement {
    div()
        .flex_none()
        .size(px(20.0))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(author_avatar_color(author)))
        .text_color(rgb(COLOR_SURFACE))
        .text_size(px(11.0))
        .font_weight(gpui::FontWeight::BOLD)
        .child(author_avatar_initial(author))
}

fn author_avatar_color(author: &str) -> u32 {
    const PALETTE: [u32; 10] = [
        0x6366f1, 0x3b82f6, 0x06b6d4, 0x14b8a6, 0x22c55e, 0x84cc16, 0xf59e0b, 0xf97316, 0xef4444,
        0xa855f7,
    ];
    let mut hash = 0u32;
    for byte in author.bytes() {
        hash = hash.wrapping_mul(31).wrapping_add(byte as u32);
    }
    PALETTE[(hash as usize) % PALETTE.len()]
}

fn author_avatar_initial(author: &str) -> String {
    author
        .trim()
        .chars()
        .find(|ch| !ch.is_whitespace())
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// 仓库切换下拉里的仓库头像：圆角方形色块 + 1~2 字母缩写，颜色按名称哈希取色。
/// 与提交行作者头像（圆形）形状区分，避免视觉混淆。
pub(crate) fn repo_avatar(name: &str) -> impl IntoElement {
    div()
        .flex_none()
        .size(px(28.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .justify_center()
        .bg(rgb(author_avatar_color(name)))
        .text_color(rgb(COLOR_SURFACE))
        .text_size(px(12.0))
        .font_weight(gpui::FontWeight::BOLD)
        .child(repo_initials(name))
}

/// 计算仓库名缩写：多段名取前两段首字母，单词名取首字母加首个内部大写字母。
/// 例如 `mc-manager`→`MM`、`EasyTier`→`ET`、`qqBot`→`QB`、`khaslana`→`K`。
fn repo_initials(name: &str) -> String {
    let segments = name
        .split(|ch: char| matches!(ch, '-' | '_' | '/' | '\\' | '.' | ' '))
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>();
    if segments.len() >= 2 {
        let first = segments[0]
            .chars()
            .next()
            .map(|ch| ch.to_uppercase().to_string());
        let second = segments[1]
            .chars()
            .next()
            .map(|ch| ch.to_uppercase().to_string());
        return format!(
            "{}{}",
            first.unwrap_or_default(),
            second.unwrap_or_default()
        );
    }
    let Some(word) = segments.first().copied() else {
        return "?".to_string();
    };
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return "?".to_string();
    };
    let mut initials = first.to_uppercase().to_string();
    // 单词名：补一个首个内部大写字母，凑成两字母缩写（如 EasyTier→ET）。
    if let Some(second) = chars.find(|ch| ch.is_uppercase()) {
        initials.push(second);
    }
    initials
}

pub(crate) fn diff_scope_label(scope: &DiffScope) -> &'static str {
    match scope {
        DiffScope::Staged => khaslana::ui_i18n::text(messages::STAGED),
        DiffScope::Unstaged => khaslana::ui_i18n::text(messages::UNSTAGED),
    }
}

pub(crate) fn diff_scope_id(scope: &DiffScope) -> &'static str {
    match scope {
        DiffScope::Staged => "staged",
        DiffScope::Unstaged => "unstaged",
    }
}

/// Git 状态 → 区分色（GitHub 风格：绿增 / 蓝改 / 红删 / 亮红冲突 / 橙更名 / 灰未跟踪）。
/// 文件列表的状态字母、徽章底色、描边均统一取此色，保证各视图配色一致。
pub(crate) fn change_state_color(state: &ChangeState) -> u32 {
    match state {
        ChangeState::Added => ui_theme::GIT_ADDED,
        ChangeState::Modified => ui_theme::GIT_MODIFIED,
        ChangeState::Deleted => ui_theme::GIT_REMOVED,
        // 冲突用最醒目的危险红，区别于普通删除
        ChangeState::Conflicted => ui_theme::DESTRUCTIVE,
        ChangeState::Renamed | ChangeState::Typechange => ui_theme::GIT_RENAMED,
        ChangeState::Untracked => ui_theme::GIT_UNTRACKED,
    }
}

/// 变更行状态徽章的背景色，与文字色统一（不再与 `change_state_color` 分歧）。
pub(crate) fn change_state_badge_bg(state: &ChangeState) -> u32 {
    change_state_color(state)
}

/// 统一的 Git 状态徽章：圆角填充底色 + 白色加粗字母。
/// 工作区变更、提交文件、贮藏文件、分支比较文件列表共用，保证视觉一致。
pub(crate) fn change_state_badge(state: Option<&ChangeState>) -> impl IntoElement + use<> {
    // 无状态（如工作区未取到状态）时显示灰色占位徽章
    let (label, bg) = match state {
        Some(s) => (s.label(), change_state_color(s)),
        None => (" ", ui_theme::GIT_UNTRACKED),
    };
    div()
        .flex_none()
        .w(px(20.0))
        .py(px(1.0))
        .rounded(px(ui_theme::RADIUS_XS))
        .bg(rgb(bg))
        .text_size(px(9.0))
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(rgb(ui_theme::PRIMARY_FOREGROUND))
        .flex()
        .items_center()
        .justify_center()
        .child(label)
}

/// 右键菜单条目行：键盘选中态用主题色打底（与悬停区分），禁用态弱化。
/// 元素 id 用稳定业务 id（`context-menu-{id}`），不用中文 label。
pub(crate) fn context_menu_row(
    id: &str,
    label: impl Into<SharedString>,
    enabled: bool,
    selected: bool,
) -> Stateful<Div> {
    let destructive = id.starts_with("delete-") || id.starts_with("discard-") || id == "reset-hard";
    div()
        .id(format!("context-menu-{id}"))
        .mx_1()
        .px_2()
        .h(px(28.0))
        .flex()
        .items_center()
        .rounded(px(ui_theme::RADIUS_XS))
        .text_color(if !enabled {
            rgb(ui_theme::CONTENT_TERTIARY)
        } else if selected {
            rgb(ui_theme::PRIMARY)
        } else if destructive {
            rgb(ui_theme::DESTRUCTIVE)
        } else {
            rgb(ui_theme::CONTENT_PRIMARY)
        })
        .bg(if selected {
            rgb(ui_theme::PRIMARY_SUBTLE)
        } else {
            rgb(ui_theme::WB_PANEL)
        })
        .when(enabled, |this| {
            this.cursor_pointer()
                .hover(|this| {
                    this.bg(rgb(ui_theme::PRIMARY_SUBTLE))
                        .text_color(rgb(ui_theme::PRIMARY))
                })
        })
        .child(label.into())
}

/// 右键菜单条目（无 Context 版）：登记键盘动作 + 鼠标点击。
///
/// `menu_id` 标识所属菜单（浮层切换时重置键盘选中），`id` 是条目的稳定
/// 业务身份——键盘执行与测试寻址都用它，不用中文 label（审查 R6）。
pub(crate) fn context_menu_item(
    view: &RepositoryView,
    menu_id: &str,
    id: &str,
    label: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&mut RepositoryView) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    let on_click = Rc::new(on_click);
    let key_action = {
        let on_click = on_click.clone();
        Rc::new(move |this: &mut RepositoryView, _cx: &mut Context<RepositoryView>| on_click(this))
            as Rc<dyn Fn(&mut RepositoryView, &mut Context<RepositoryView>)>
    };
    let selected = view.register_context_menu_action(menu_id, id, enabled, key_action);
    let hover_menu_id = menu_id.to_string();
    let hover_id = id.to_string();
    context_menu_row(id, label, enabled, selected).on_click(cx.listener(
        move |this, _event, _window, cx| {
            cx.stop_propagation();
            if enabled {
                on_click(this);
                cx.notify();
            }
        },
    ))
    .on_mouse_move(cx.listener(move |this, _event: &MouseMoveEvent, _window, cx| {
        if enabled && this.select_context_menu_action(&hover_menu_id, &hover_id) {
            cx.notify();
        }
    }))
}

/// 右键菜单条目（带 Context 版）：动作需要 `Context`（剪贴板、弹窗等）时用。
pub(crate) fn context_menu_item_with_context(
    view: &RepositoryView,
    menu_id: &str,
    id: &str,
    label: impl Into<SharedString>,
    enabled: bool,
    on_click: impl Fn(&mut RepositoryView, &mut Context<RepositoryView>) + 'static,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    let on_click = Rc::new(on_click);
    let key_action = {
        let on_click = on_click.clone();
        Rc::new(
            move |this: &mut RepositoryView, cx: &mut Context<RepositoryView>| on_click(this, cx),
        ) as Rc<dyn Fn(&mut RepositoryView, &mut Context<RepositoryView>)>
    };
    let selected = view.register_context_menu_action(menu_id, id, enabled, key_action);
    let hover_menu_id = menu_id.to_string();
    let hover_id = id.to_string();
    context_menu_row(id, label, enabled, selected).on_click(cx.listener(
        move |this, _event, _window, cx| {
            cx.stop_propagation();
            if enabled {
                on_click(this, cx);
                cx.notify();
            }
        },
    ))
    .on_mouse_move(cx.listener(move |this, _event: &MouseMoveEvent, _window, cx| {
        if enabled && this.select_context_menu_action(&hover_menu_id, &hover_id) {
            cx.notify();
        }
    }))
}

pub(crate) fn menu_separator() -> impl IntoElement {
    div()
        .h(px(1.0))
        .mx_1()
        .my_1()
        .bg(rgb(ui_theme::BORDER_MUTED))
}

/// 语法高亮文本：有 span 时整行一个 StyledText 元素、按 utf8 字节区间上色；
/// 未覆盖区间沿用父容器的 text_color（调用方已设的 kind 色/前景色即兜底）。
/// 无 span（语言未识别、超出守卫或该行无高亮）时退回普通 String 子元素，
/// 与既有渲染路径完全一致。
///
/// 宽度测量：StyledText 与 String 子元素走同一 TextLayout 路径，
/// uniform_list 的 with_width_from_item 最宽行测量与 Unconstrained
/// 横向滚动不受影响。span 颜色是 syntect 字面色（非主题 token），
/// 直接经 gpui::rgb 解析，不过 theme::rgb 的 token 解析。
pub(crate) fn syntax_styled_text(line: &str, spans: Option<&[SyntaxSpan]>) -> gpui::AnyElement {
    let Some(spans) = spans.filter(|spans| !spans.is_empty()) else {
        return div().child(line.to_string()).into_any_element();
    };
    StyledText::new(line.to_string())
        .with_highlights(spans.iter().map(|span| {
            (
                span.start..span.end,
                HighlightStyle {
                    color: Some(gpui::rgb(span.color).into()),
                    ..Default::default()
                },
            )
        }))
        .into_any_element()
}

/// 取当前主题变体下某行的语法高亮 span；变体不符（主题已切换待重算）或
/// 该行无高亮时返回 None（回退整行默认前景色）。
pub(crate) fn syntax_spans_for_line(
    spans: &Option<std::sync::Arc<khaslana::syntax::SyntaxSpans>>,
    line_index: usize,
) -> Option<&[SyntaxSpan]> {
    spans
        .as_ref()
        .filter(|spans| spans.dark == ui_theme::active_variant().is_dark())
        .and_then(|spans| spans.lines.get(line_index).map(Vec::as_slice))
        .filter(|spans| !spans.is_empty())
}

pub(crate) fn diff_header_toggle(
    label: &'static str,
    target: DiffHeaderTarget,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    div()
        .id(match target {
            DiffHeaderTarget::Worktree => "diff-header-toggle",
            DiffHeaderTarget::History => "history-diff-header-toggle",
            DiffHeaderTarget::Recovery => "recovery-diff-header-toggle",
            DiffHeaderTarget::Stash => "stash-diff-header-toggle",
            DiffHeaderTarget::Browse => "browse-diff-header-toggle",
        })
        .flex()
        .w_full()
        .min_w(px(0.0))
        .h(px(DIFF_ROW_HEIGHT))
        .min_h(px(DIFF_ROW_HEIGHT))
        .line_height(px(DIFF_ROW_HEIGHT))
        .overflow_hidden()
        .items_center()
        .gap_2()
        .px_2()
        .bg(rgb(COLOR_HEADER_BG))
        .text_color(rgb(COLOR_TEXT_MUTED))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(COLOR_BLUE_SOFT)))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(move |this, _event, _window, cx| {
            match target {
                DiffHeaderTarget::Worktree => this.toggle_diff_headers(),
                DiffHeaderTarget::History => this.toggle_history_diff_headers(),
                DiffHeaderTarget::Recovery => {
                    this.recovery.preview.headers_expanded = !this.recovery.preview.headers_expanded;
                }
                DiffHeaderTarget::Stash => this.toggle_stash_diff_headers(),
                DiffHeaderTarget::Browse => this.toggle_browse_diff_headers(),
            }
            cx.notify();
        }))
        .child(
            div()
                .flex_none()
                .w(px(108.0))
                .text_align(gpui::TextAlign::Right)
                .text_color(rgb(COLOR_TEXT_FAINT))
                .child(""),
        )
        .child(label)
}

/// 归并后的单段行内高亮：既可只带语法前景，也可只带词级背景，或两者叠加。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DiffHighlightRun {
    pub range: Range<usize>,
    pub fg_rgb: Option<u32>,
    pub word_highlight: bool,
}

/// 扫描线归并语法前景 span 与词级差异背景区间，产出满足 GPUI `StyledText::with_highlights`
/// 契约（严格升序、互不重叠、落在 UTF-8 字符边界内）的高亮分段列表。
pub(crate) fn merge_diff_highlight_runs(
    line: &str,
    syntax: Option<&[SyntaxSpan]>,
    word_changes: Option<&[Range<usize>]>,
) -> Vec<DiffHighlightRun> {
    let line_len = line.len();
    let syntax = syntax.unwrap_or(&[]);
    let words = word_changes.unwrap_or(&[]);
    if line_len == 0 || (syntax.is_empty() && words.is_empty()) {
        return Vec::new();
    }

    let mut clean_syntax: Vec<SyntaxSpan> = syntax
        .iter()
        .filter_map(|span| {
            let start = span.start.min(line_len);
            let end = span.end.min(line_len);
            (start < end && line.is_char_boundary(start) && line.is_char_boundary(end)).then_some(
                SyntaxSpan {
                    start,
                    end,
                    color: span.color,
                },
            )
        })
        .collect();
    clean_syntax.sort_by_key(|span| (span.start, span.end));

    let mut clean_words: Vec<Range<usize>> = words
        .iter()
        .filter_map(|range| {
            let start = range.start.min(line_len);
            let end = range.end.min(line_len);
            (start < end && line.is_char_boundary(start) && line.is_char_boundary(end))
                .then_some(start..end)
        })
        .collect();
    clean_words.sort_by_key(|range| (range.start, range.end));

    let mut boundaries = Vec::with_capacity((clean_syntax.len() + clean_words.len()) * 2);
    for span in &clean_syntax {
        boundaries.push(span.start);
        boundaries.push(span.end);
    }
    for range in &clean_words {
        boundaries.push(range.start);
        boundaries.push(range.end);
    }
    boundaries.sort_unstable();
    boundaries.dedup();
    if boundaries.len() < 2 {
        return Vec::new();
    }

    let mut runs: Vec<DiffHighlightRun> = Vec::with_capacity(boundaries.len());
    let mut si = 0usize;
    let mut wi = 0usize;
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        while si < clean_syntax.len() && clean_syntax[si].end <= start {
            si += 1;
        }
        let fg_rgb = clean_syntax
            .get(si)
            .filter(|span| span.start <= start && span.end >= end)
            .map(|span| span.color);

        while wi < clean_words.len() && clean_words[wi].end <= start {
            wi += 1;
        }
        let word_highlight = clean_words
            .get(wi)
            .is_some_and(|range| range.start <= start && range.end >= end);

        if fg_rgb.is_none() && !word_highlight {
            continue;
        }
        if let Some(last) = runs.last_mut()
            && last.range.end == start
            && last.fg_rgb == fg_rgb
            && last.word_highlight == word_highlight
        {
            last.range.end = end;
        } else {
            runs.push(DiffHighlightRun {
                range: start..end,
                fg_rgb,
                word_highlight,
            });
        }
    }
    runs
}

/// 差异行富文本：同时叠加 syntect 语法前景色与行内词级差异背景色；
/// 两者皆空时直接回退普通文本，保持与原有渲染路径一致的开销与测量行为。
pub(crate) fn diff_styled_text(
    line: &str,
    syntax: Option<&[SyntaxSpan]>,
    word_changes: Option<&[Range<usize>]>,
    word_bg_token: Option<u32>,
) -> gpui::AnyElement {
    let active_words = word_bg_token.and(word_changes).filter(|w| !w.is_empty());
    let active_syntax = syntax.filter(|s| !s.is_empty());
    if active_syntax.is_none() && active_words.is_none() {
        return div().child(line.to_string()).into_any_element();
    }
    let runs = merge_diff_highlight_runs(line, active_syntax, active_words);
    if runs.is_empty() {
        return div().child(line.to_string()).into_any_element();
    }
    let word_bg_color = word_bg_token.map(rgb);
    StyledText::new(line.to_string())
        .with_highlights(runs.into_iter().map(|run| {
            (
                run.range,
                HighlightStyle {
                    color: run.fg_rgb.map(|color| gpui::rgb(color).into()),
                    background_color: run
                        .word_highlight
                        .then_some(word_bg_color)
                        .flatten()
                        .map(Into::into),
                    ..Default::default()
                },
            )
        }))
        .into_any_element()
}

pub(crate) fn diff_line(
    kind: DiffLineKind,
    old_lineno: Option<u32>,
    new_lineno: Option<u32>,
    content: String,
    syntax: Option<&[SyntaxSpan]>,
    word_changes: Option<&[Range<usize>]>,
) -> impl IntoElement {
    let is_hunk_header = kind == DiffLineKind::Header && content.starts_with("@@");
    let word_bg_token = match kind {
        DiffLineKind::Added => Some(ui_theme::DIFF_ADDED_WORD_BG),
        DiffLineKind::Removed => Some(ui_theme::DIFF_REMOVED_WORD_BG),
        DiffLineKind::Header | DiffLineKind::Context => None,
    };
    let syntax = if is_hunk_header { None } else { syntax };
    let word_changes = if is_hunk_header { None } else { word_changes };
    let code_el = diff_styled_text(&content, syntax, word_changes, word_bg_token);
    diff_line_with_element(kind, old_lineno, new_lineno, is_hunk_header, code_el, None)
}

pub(crate) fn diff_line_with_element(
    kind: DiffLineKind,
    old_lineno: Option<u32>,
    new_lineno: Option<u32>,
    is_hunk_header: bool,
    code_element: gpui::AnyElement,
    gutter_on_mouse_down: Option<
        Box<dyn Fn(&gpui::MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static>,
    >,
) -> impl IntoElement {
    let (bg, fg) = match kind {
        DiffLineKind::Added => (ui_theme::DIFF_ADDED_BG, ui_theme::DIFF_ADDED_TEXT),
        DiffLineKind::Removed => (ui_theme::DIFF_REMOVED_BG, ui_theme::DIFF_REMOVED_TEXT),
        DiffLineKind::Header => (ui_theme::DIFF_HEADER_BG, ui_theme::DIFF_HEADER_TEXT),
        // 上下文行与差异正文区同底色（`WB_DIFF_SURFACE`），代码区保持平整、
        // 不随面板悬浮感分色；行号列同理，否则 gutter 会出现一条色带。
        DiffLineKind::Context => (ui_theme::WB_DIFF_SURFACE, ui_theme::CONTENT_PRIMARY),
    };
    let old_lineno = old_lineno.map(|line| line.to_string()).unwrap_or_default();
    let new_lineno = new_lineno.map(|line| line.to_string()).unwrap_or_default();
    // hunk 头的行号列与正文同底色，避免与行号列的底色形成色带断裂。
    let lineno_bg = if is_hunk_header {
        ui_theme::DIFF_HUNK_BG
    } else {
        ui_theme::WB_DIFF_SURFACE
    };

    let gutter = div()
        .flex_none()
        .flex()
        .items_center()
        .cursor_default()
        .when_some(gutter_on_mouse_down, |this, handler| {
            this.cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    handler(event, window, cx);
                })
        })
        .child(diff_lineno(old_lineno, lineno_bg))
        .child(diff_lineno(new_lineno, lineno_bg))
        .child(diff_marker(&kind, is_hunk_header, bg));

    div()
        .flex()
        .w_full()
        .min_w(px(0.0))
        .h(px(DIFF_ROW_HEIGHT))
        .min_h(px(DIFF_ROW_HEIGHT))
        .line_height(px(DIFF_ROW_HEIGHT))
        .overflow_hidden()
        .items_center()
        .cursor_text()
        .map(|this| {
            if is_hunk_header {
                // hunk 分隔行：更明显的底色 + 上下边框，与整体底色拉开层次。
                this.border_t_1()
                    .border_b_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::DIFF_HUNK_BG))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
            } else {
                this.bg(rgb(bg)).text_color(rgb(fg))
            }
        })
        .child(gutter)
        .child(
            div()
                .flex_none()
                .h(px(DIFF_ROW_HEIGHT))
                .line_height(px(DIFF_ROW_HEIGHT))
                .overflow_hidden()
                .px_2()
                .whitespace_nowrap()
                .cursor_text()
                .map(|this| {
                    if is_hunk_header {
                        // 行号范围渲染为圆角小胶囊，进一步与正文区分。
                        this.px_2()
                            .rounded(px(ui_theme::RADIUS_XS))
                            .bg(rgb(ui_theme::SURFACE_SUNKEN))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(px(11.0))
                    } else {
                        this
                    }
                })
                .child(code_element),
        )
}

/// 差异行首的 `+` / `-` 标记列：开启语法高亮覆盖前景色后仍保留清晰直观的增删符号提示。
fn diff_marker(kind: &DiffLineKind, is_hunk_header: bool, row_bg: u32) -> impl IntoElement {
    let (symbol, color, bg) = if is_hunk_header {
        ("", ui_theme::CONTENT_SECONDARY, ui_theme::DIFF_HUNK_BG)
    } else {
        match kind {
            DiffLineKind::Added => ("+", ui_theme::DIFF_ADDED_TEXT, row_bg),
            DiffLineKind::Removed => ("-", ui_theme::DIFF_REMOVED_TEXT, row_bg),
            DiffLineKind::Context | DiffLineKind::Header => ("", ui_theme::CONTENT_TERTIARY, row_bg),
        }
    };
    div()
        .flex_none()
        .w(px(16.0))
        .text_align(gpui::TextAlign::Center)
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(color))
        .bg(rgb(bg))
        .child(symbol)
}

fn diff_lineno(line: String, bg: u32) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(46.0))
        .px_1()
        .text_align(gpui::TextAlign::Right)
        .text_color(rgb(COLOR_TEXT_FAINT))
        .bg(rgb(bg))
        .child(line)
}

#[cfg(test)]
#[path = "tests/ui_helpers.rs"]
mod tests;

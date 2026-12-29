use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, DispatchPhase, Div, ElementId, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, SharedString, Stateful,
    Styled, Window, canvas, div, prelude::*, px, relative, svg,
};

use crate::assets::icon;
use crate::theme::{self, hex, white, with_alpha};

const THUMB: f32 = 12.0;

pub fn heading(text: SharedString) -> Div {
    div()
        .mb(px(6.))
        .text_size(px(14.))
        .font_weight(FontWeight::BOLD)
        .text_color(hex(theme::BODY))
        .child(text)
}

pub fn hint(text: impl Into<SharedString>) -> Div {
    div()
        .mt(px(4.))
        .text_size(px(theme::SMALL_SIZE))
        .text_color(with_alpha(hex(theme::BODY), 0.7))
        .child(text.into())
}

pub fn rule() -> Div {
    div().my(px(16.)).h(px(1.)).bg(white(0.1))
}

pub fn boxed() -> Div {
    div()
        .w_full()
        .rounded(px(8.))
        .border_1()
        .border_color(theme::border())
        .bg(with_alpha(hex(theme::DARK_BACKGROUND), 0.5))
        .text_size(px(13.))
        .text_color(hex(theme::BODY))
}

pub fn line() -> Div {
    div()
        .min_h(px(34.))
        .px(px(12.))
        .flex()
        .items_center()
        .gap(px(8.))
}

pub fn bar() -> Div {
    boxed()
        .min_h(px(36.))
        .px(px(4.))
        .flex()
        .items_center()
        .gap(px(8.))
}

pub fn glyph(name: &str) -> gpui::Svg {
    svg()
        .path(icon(name))
        .size(px(14.))
        .flex_none()
        .text_color(hex(theme::BODY))
}

pub fn lead(name: &str) -> Div {
    div().ml(px(8.)).flex_none().child(glyph(name))
}

pub fn name(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(text.into())
}

pub fn note(text: impl Into<SharedString>) -> Div {
    name(text)
        .text_size(px(theme::SMALL_SIZE))
        .text_color(with_alpha(hex(theme::BODY), 0.7))
}

pub fn mini(
    id: impl Into<ElementId>,
    glyph_name: &str,
    title: SharedString,
    click: impl Fn(&mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    crate::components::title_tip::title(
        div()
            .id(id)
            .map(crate::components::focus::keyboard_button)
            .size(px(28.))
            .flex_none()
            .rounded(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(white(0.12)))
            .on_click(move |_, window, cx| click(window, cx))
            .child(glyph(glyph_name)),
        title,
    )
}

#[derive(Clone, Default)]
pub struct SliderState {
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    dragging: Rc<Cell<bool>>,
}

fn fraction_at(x: f32, left: f32, width: f32) -> f32 {
    ((x - left - THUMB / 2.0) / (width - THUMB).max(1.0)).clamp(0.0, 1.0)
}

pub fn slider(
    id: impl Into<ElementId>,
    state: &SliderState,
    fraction: f32,
    width: f32,
    change: impl Fn(f32, &mut App) + 'static,
) -> AnyElement {
    let change = Rc::new(change);
    let at = {
        let bounds = state.bounds.clone();
        move |x: Pixels| {
            bounds
                .get()
                .map(|b| fraction_at(f32::from(x), f32::from(b.origin.x), f32::from(b.size.width)))
        }
    };
    let (press, press_at, dragging) = (change.clone(), at.clone(), state.dragging.clone());
    let (bounds, held) = (state.bounds.clone(), state.dragging.clone());
    div()
        .id(id)
        .relative()
        .flex_none()
        .w(px(width))
        .h(px(24.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
            dragging.set(true);
            if let Some(f) = press_at(ev.position.x) {
                press(f, cx);
            }
        })
        .child(
            canvas(
                move |b, _, _| bounds.set(Some(b)),
                move |_, _, window, _| {
                    let up = held.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase != DispatchPhase::Capture || !held.get() {
                            return;
                        }
                        if ev.pressed_button != Some(MouseButton::Left) {
                            held.set(false);
                        } else if let Some(f) = at(ev.position.x) {
                            change(f, cx);
                        }
                    });
                    window.on_mouse_event(move |_: &MouseUpEvent, _, _, _| up.set(false));
                },
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(10.))
                .h(px(4.))
                .rounded(px(2.))
                .bg(hex(0x050505))
                .overflow_hidden()
                .child(div().h_full().w(relative(fraction)).bg(hex(theme::MUTED))),
        )
        .child(
            div()
                .absolute()
                .top(px(6.))
                .left(relative(fraction))
                .ml(px(-THUMB * fraction))
                .size(px(THUMB))
                .rounded_full()
                .bg(hex(theme::MUTED)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_slider_stays_in_its_range(
            x in -5000f32..5000.0, left in 0f32..3000.0, width in 0f32..500.0,
        ) {
            prop_assert!((0.0..=1.0).contains(&fraction_at(x, left, width)));
        }
    }
}

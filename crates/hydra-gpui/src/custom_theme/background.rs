use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AnyElement, App, Bounds, IntoElement, ParentElement, Pixels, RenderImage, Rgba, Styled, Window,
    canvas, div, point, px, size,
};
use hydra_theme::State;
use image::{RgbaImage, imageops::FilterType};

use super::slot;
use crate::theme::{self, black, hex, with_alpha};

const MAX_WIDTH: u32 = 2560;
const BLUR_WIDTH: f32 = 1280.0;
const BLUR_SIGMA: f32 = 3.0;
const MIN_WIDTH: f32 = 128.0;
const PANEL_ALPHA: f32 = 0.62;
const CARD_ALPHA: f32 = 0.72;
const LIST_ALPHA: f32 = 0.3;

#[derive(Clone)]
struct Shown {
    file: PathBuf,
    blur: u32,
    image: Arc<RenderImage>,
    dim: u32,
    see_through: bool,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

fn blur_plan(width: u32, blur: u32) -> (u32, f32) {
    let full = width.clamp(1, MAX_WIDTH);
    if blur == 0 {
        return (full, 0.0);
    }
    let wanted = (BLUR_WIDTH * BLUR_SIGMA / blur as f32).max(MIN_WIDTH) as u32;
    let kept = full.min(wanted).max(1);
    (kept, blur as f32 * kept as f32 / BLUR_WIDTH)
}

pub fn blurred(picture: &RgbaImage, blur: u32) -> RgbaImage {
    let (width, sigma) = blur_plan(picture.width(), blur);
    let height =
        ((picture.height() as f32 * width as f32 / picture.width().max(1) as f32) as u32).max(1);
    let small = if width == picture.width() {
        picture.clone()
    } else {
        image::imageops::resize(picture, width, height, FilterType::Triangle)
    };
    if sigma > 0.0 {
        image::imageops::fast_blur(&small, sigma)
    } else {
        small
    }
}

pub fn open(file: &Path, max_width: u32) -> Option<RgbaImage> {
    let bytes = std::fs::read(file).ok()?;
    let picture = hydra_media::images::open_bytes(&bytes)?;
    Some(if picture.width() > max_width {
        picture.thumbnail(max_width, u32::MAX).to_rgba8()
    } else {
        picture.to_rgba8()
    })
}

pub fn apply(file: Option<PathBuf>, blur: u32, dim: u32, see_through: bool, cx: &mut App) {
    let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let Some(file) = file else {
        replace(None, cx);
        return;
    };
    let ready = SHOWN.with(|s| {
        s.borrow()
            .as_ref()
            .filter(|s| s.file == file && s.blur == blur)
            .map(|s| s.image.clone())
    });
    let show = move |file, image, cx: &mut App| {
        replace(
            Some(Shown {
                file,
                blur,
                image,
                dim,
                see_through,
            }),
            cx,
        );
    };
    if let Some(image) = ready {
        show(file, image, cx);
        return;
    }
    let read = file.clone();
    crate::ui_thread::spawn(
        "custom-background",
        move || open(&read, MAX_WIDTH).map(|p| crate::images::render_image(blurred(&p, blur))),
        move |image, cx| {
            if GENERATION.load(Ordering::Acquire) != generation {
                return;
            }
            match image {
                Some(image) => show(file, image, cx),
                None => {
                    log::warn!("custom theme: couldn't open {}", file.display());
                    replace(None, cx);
                }
            }
        },
    );
}

fn replace(shown: Option<Shown>, cx: &mut App) {
    let kept = shown.as_ref().map(|s| s.image.id);
    let old = SHOWN.with(|s| s.replace(shown));
    if let Some(old) = old.filter(|o| Some(o.image.id) != kept)
        && let Some(window) = crate::shell::main_window(cx)
    {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| {
                let _ = window.drop_image(old.image);
            });
        });
    }
    cx.refresh_windows();
}

pub fn is_shown() -> bool {
    SHOWN.with(|s| s.borrow().is_some())
}

pub fn see_through() -> bool {
    SHOWN.with(|s| s.borrow().as_ref().is_some_and(|s| s.see_through))
}

fn cover(iw: f32, ih: f32, aw: f32, ah: f32) -> (f32, f32) {
    let k = (aw / iw.max(1.0)).max(ah / ih.max(1.0));
    (iw * k, ih * k)
}

fn paint(image: &Arc<RenderImage>, dim: u32, bounds: Bounds<Pixels>, window: &mut Window) {
    let natural = image.size(0);
    let (aw, ah) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let (w, h) = cover(natural.width.0 as f32, natural.height.0 as f32, aw, ah);
    let at = Bounds::new(
        point(
            bounds.origin.x + px((aw - w) / 2.0),
            bounds.origin.y + px((ah - h) / 2.0),
        ),
        size(px(w), px(h)),
    );
    let _ = window.paint_image(bounds, at, Default::default(), 0.0, image.clone(), 0, false);
    if dim > 0 {
        window.paint_quad(gpui::PaintQuad::new(bounds).background(black(dim as f32 / 100.0)));
    }
}

pub fn picture(image: Arc<RenderImage>, dim: u32) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| paint(&image, dim, bounds, window),
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

pub fn layer() -> Option<AnyElement> {
    let shown = SHOWN.with(|s| s.borrow().clone())?;
    Some(
        div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .child(picture(shown.image, shown.dim))
            .into_any_element(),
    )
}

pub fn panel_color(slot: &str, native: u32, alpha: f32) -> Rgba {
    let own = super::with_style(slot, State::Normal, |s| {
        s.background
            .as_ref()
            .filter(|b| b.layers.is_empty())
            .and_then(|b| b.color)
            .map(super::apply::rgba)
    })
    .flatten()
    .filter(|c| c.alpha > 0.0);
    let mut color = own.unwrap_or_else(|| hex(native));
    color.alpha = color.alpha.min(alpha);
    color
}

pub fn surface_color(slot: &str) -> Option<Rgba> {
    if !is_shown() {
        return None;
    }
    let clear = black(0.0);
    match slot {
        slot::CONTAINER
        | slot::CONTENT
        | slot::HOME
        | slot::DOWNLOADS
        | slot::CATALOGUE
        | slot::LIBRARY
        | slot::NOTIFICATIONS
        | slot::GAME_DETAILS
        | slot::PROFILE_CONTENT
        | slot::SETTINGS => Some(clear),
        _ if !see_through() => None,
        slot::SIDEBAR | slot::SIDEBAR_CONTAINER | slot::TITLE_BAR => {
            Some(panel_color(slot, theme::DARK_BACKGROUND, PANEL_ALPHA))
        }
        slot::SETTINGS_CONTENT => Some(panel_color(slot, theme::BACKGROUND, CARD_ALPHA)),
        slot::SETTINGS_SIDEBAR => Some(panel_color(slot, 0x050505, LIST_ALPHA)),
        slot::SETTINGS_PANEL => Some(clear),
        _ => None,
    }
}

pub fn preview_panel(see_through: bool) -> Rgba {
    with_alpha(
        hex(theme::DARK_BACKGROUND),
        if see_through { PANEL_ALPHA } else { 1.0 },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_blurred_picture_is_small(width in 1u32..20_000, blur in 0u32..=30) {
            let (kept, sigma) = blur_plan(width, blur);
            prop_assert!(kept >= 1 && kept <= width.min(MAX_WIDTH));
            prop_assert!((sigma / kept as f32 - blur as f32 / BLUR_WIDTH).abs() < 1e-5);
            prop_assert!(sigma <= BLUR_SIGMA + 0.1);
        }

        #[test]
        fn a_cover_fills_its_box(
            iw in 1f32..5000.0, ih in 1f32..5000.0, aw in 1f32..5000.0, ah in 1f32..5000.0,
        ) {
            let (w, h) = cover(iw, ih, aw, ah);
            prop_assert!(w >= aw * 0.999 && h >= ah * 0.999);
            prop_assert!((w / h / (iw / ih) - 1.0).abs() < 1e-3);
        }
    }
}

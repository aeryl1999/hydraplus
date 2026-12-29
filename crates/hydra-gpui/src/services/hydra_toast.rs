use gpui::{App, SharedString};
use hydra_bp_data::toast::{ToastOptions, ToastType};

use crate::big_picture::components::toast as big_picture;
use crate::components::toast as main;
pub use main::{DEFAULT_MS, Kind};

pub fn show(
    kind: Kind,
    title: impl Into<SharedString>,
    message: Option<SharedString>,
    ms: u64,
    cx: &mut App,
) {
    let title = title.into();
    if !crate::big_picture::is_open() {
        main::show(kind, title, message, ms, cx);
        return;
    }
    let options = ToastOptions {
        message: message.map(|m| m.to_string()),
        ..Default::default()
    };
    let kind = match kind {
        Kind::Success => ToastType::Success,
        Kind::Error => ToastType::Error,
        _ => ToastType::Warning,
    };
    big_picture::show(kind, title.to_string(), options, cx);
}

pub fn success(title: impl Into<SharedString>, cx: &mut App) {
    show(Kind::Success, title, None, DEFAULT_MS, cx);
}

pub fn error(title: impl Into<SharedString>, cx: &mut App) {
    show(Kind::Error, title, None, DEFAULT_MS, cx);
}

pub fn error_with(
    title: impl Into<SharedString>,
    message: impl Into<SharedString>,
    ms: u64,
    cx: &mut App,
) {
    show(Kind::Error, title, Some(message.into()), ms, cx);
}

pub fn warning(title: impl Into<SharedString>, cx: &mut App) {
    show(Kind::Warning, title, None, DEFAULT_MS, cx);
}

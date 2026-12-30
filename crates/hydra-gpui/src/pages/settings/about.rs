use std::sync::{Arc, LazyLock};
use std::time::Instant;

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, Image, ImageFormat, SharedString,
    Window, actions, div, img, px, relative, svg,
};
use hydra_core::self_update::{self, BuildLabel, InstallKind, Release, Section};
use hydra_i18n::I18n;

use crate::app::{i18n, tr};
use crate::assets::icon;
use crate::components::modal::{ModalAnim, ModalSpec, modal_frame_sized};
use crate::components::switch::switch;
use crate::components::title_tip::title;
use crate::components::{ButtonTheme, button};
use crate::services::external::open_external;
use crate::services::updates::{self, Status, View};
use crate::theme::{self, hex, white};

const REPOSITORY: &str = "https://github.com/aeryl1999/hydraplus";
const TEAL: u32 = 0x16b195;
const GREY: u32 = 0x8a8f9c;
const AMBER: u32 = 0xe8b56a;
const RED: u32 = 0xff6b81;

static ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../resources/hydra.png").to_vec(),
    ))
});

actions!(about, [CloseNotes]);

pub fn key_bindings() -> Vec<gpui::KeyBinding> {
    vec![gpui::KeyBinding::new(
        "escape",
        CloseNotes,
        Some("UpdateNotes"),
    )]
}

pub struct About {
    notes: Option<ModalAnim>,
    focus: FocusHandle,
}

struct AboutGlobal(Entity<About>);

impl gpui::Global for AboutGlobal {}

pub fn entity(cx: &mut App) -> Entity<About> {
    if let Some(page) = cx.try_global::<AboutGlobal>() {
        return page.0.clone();
    }
    let page = cx.new(|cx| About {
        notes: None,
        focus: cx.focus_handle(),
    });
    cx.set_global(AboutGlobal(page.clone()));
    page
}

type Action = (&'static str, &'static str, fn(&mut App));

struct Row {
    glyph: &'static str,
    color: u32,
    title: SharedString,
    sub: SharedString,
    bar: Option<f32>,
    secondary: Option<Action>,
    primary: Option<Action>,
}

fn megabytes(bytes: u64) -> String {
    let size = bytes as f64 / 1e6;
    if size < 10.0 {
        format!("{size:.1}")
    } else {
        format!("{size:.0}")
    }
}

fn versioned(text: &I18n, key: &str, version: Option<BuildLabel>) -> String {
    let version = version.map(|label| label.to_string()).unwrap_or_default();
    text.t_with(key, &[("version", version.as_str().into())])
}

fn from_current(text: &I18n, key: &str) -> String {
    let current = self_update::installed_label().to_string();
    text.t_with(key, &[("current", current.as_str().into())])
}

fn amount(text: &I18n, key: &str, view: &View) -> String {
    text.t_with(
        key,
        &[
            ("done", megabytes(view.done).as_str().into()),
            ("total", megabytes(view.total).as_str().into()),
        ],
    )
}

fn checked(text: &I18n, at: Option<u64>, now: u64) -> String {
    match at {
        None => String::new(),
        Some(at) if now.saturating_sub(at) < 3600 => text.t("updates.checked_now"),
        Some(at) => {
            let hours = now.saturating_sub(at) / 3600;
            let (key, name, count) = match hours / 24 {
                0 => ("updates.checked_hours", "hours", hours),
                1 => ("updates.checked_day", "days", 1),
                days => ("updates.checked_days", "days", days),
            };
            text.t_with(key, &[(name, count.to_string().as_str().into())])
        }
    }
}

fn remaining(text: &I18n, seconds: u64) -> String {
    let (key, count) = match seconds {
        0..60 => ("updates.seconds", seconds),
        60..3600 => ("updates.minutes", seconds.div_ceil(60)),
        _ => ("updates.hours", seconds.div_ceil(3600)),
    };
    text.t_with(key, &[("count", count.to_string().as_str().into())])
}

fn open_releases(_: &mut App) {
    open_external(&format!("{REPOSITORY}/releases"));
}

fn row(text: &I18n, view: &View, now: u64) -> Row {
    let fraction = if view.total == 0 {
        0.0
    } else {
        (view.done as f32 / view.total as f32).clamp(0.0, 1.0)
    };
    let plain = |glyph, color, title: String, sub: String| Row {
        glyph,
        color,
        title: title.into(),
        sub: sub.into(),
        bar: None,
        secondary: None,
        primary: None,
    };
    let check: Action = ("update-check", "updates.check", |_| updates::check());
    let again: Action = ("update-again", "updates.try_again", |_| updates::download());
    let releases: Action = ("update-releases", "updates.releases", open_releases);
    let cancel: Action = ("update-cancel", "updates.cancel", |_| updates::cancel());
    match view.status {
        Status::Idle => Row {
            primary: Some(check),
            ..plain("check", GREY, text.t("updates.not_checked"), String::new())
        },
        Status::Checking => plain("check", GREY, text.t("updates.checking"), String::new()),
        Status::Unreachable => Row {
            primary: Some(check),
            ..plain(
                "alert",
                AMBER,
                text.t("updates.unreachable"),
                text.t("updates.unreachable_sub"),
            )
        },
        Status::UpToDate => Row {
            primary: Some(check),
            ..plain(
                "check",
                GREY,
                text.t("updates.current"),
                checked(text, view.checked_at, now),
            )
        },
        Status::Available => {
            let current = self_update::installed_label().to_string();
            let sub = text.t_with(
                "updates.available_sub",
                &[
                    ("size", megabytes(view.total).as_str().into()),
                    ("current", current.as_str().into()),
                ],
            );
            Row {
                primary: Some(("update-start", "updates.update", |_| updates::download())),
                ..plain(
                    "download",
                    TEAL,
                    versioned(text, "updates.available", view.latest),
                    sub,
                )
            }
        }
        Status::Downloading => {
            let mut sub = amount(text, "updates.progress", view);
            if view.speed > 0 {
                let speed = megabytes(view.speed);
                let left = remaining(text, view.total.saturating_sub(view.done) / view.speed);
                sub = format!(
                    "{sub} · {} · {}",
                    text.t_with("updates.speed", &[("speed", speed.as_str().into())]),
                    text.t_with("updates.left", &[("time", left.as_str().into())]),
                );
            }
            Row {
                bar: Some(fraction),
                secondary: Some(("update-pause", "updates.pause", |_| updates::pause())),
                ..plain(
                    "download",
                    TEAL,
                    versioned(text, "updates.downloading", view.latest),
                    sub,
                )
            }
        }
        Status::Paused => Row {
            bar: Some(fraction),
            secondary: Some(cancel),
            primary: Some(("update-resume", "updates.resume", |_| updates::download())),
            ..plain(
                "pause",
                GREY,
                text.t("updates.paused"),
                amount(text, "updates.saved", view),
            )
        },
        Status::Waiting => {
            let wait = remaining(text, view.retry_in.into());
            let sub = format!(
                "{} · {}",
                amount(text, "updates.saved", view),
                text.t_with("updates.retrying", &[("time", wait.as_str().into())]),
            );
            Row {
                bar: Some(fraction),
                secondary: Some(cancel),
                primary: Some(("update-retry", "updates.retry", |_| updates::retry())),
                ..plain("alert", AMBER, text.t("updates.waiting"), sub)
            }
        }
        Status::Verifying => Row {
            bar: Some(1.0),
            ..plain(
                "shield",
                TEAL,
                text.t("updates.verifying"),
                "SHA-256".into(),
            )
        },
        Status::Ready => Row {
            primary: Some(("update-restart", "updates.restart", updates::restart)),
            ..plain(
                "check",
                TEAL,
                versioned(text, "updates.ready", view.latest),
                text.t("updates.restart_hint"),
            )
        },
        Status::Mismatch => Row {
            primary: Some(again),
            ..plain(
                "alert",
                RED,
                text.t("updates.mismatch"),
                from_current(text, "updates.mismatch_sub"),
            )
        },
        Status::Failed => Row {
            primary: Some(again),
            ..plain(
                "alert",
                RED,
                text.t("updates.failed"),
                text.t("updates.failed_sub"),
            )
        },
        Status::DidNotStart => Row {
            primary: Some(again),
            ..plain(
                "alert",
                RED,
                versioned(text, "updates.did_not_start", view.latest),
                from_current(text, "updates.went_back"),
            )
        },
        Status::NeedsPackage => {
            let sub = if self_update::current_install() == InstallKind::AppImage {
                "updates.package_appimage"
            } else {
                "updates.package_sub"
            };
            Row {
                primary: Some(releases),
                ..plain(
                    "alert",
                    AMBER,
                    versioned(text, "updates.package", view.latest),
                    text.t(sub),
                )
            }
        }
    }
}

fn action_glyph(id: &str) -> &'static str {
    match id {
        "update-check" | "update-again" | "update-retry" | "update-restart" => "sync",
        "update-start" => "arrow-up-16",
        "update-pause" => "pause",
        "update-resume" => "play-fill",
        "update-releases" => "link-external",
        "update-cancel" => "x",
        _ => "",
    }
}

fn primary_theme(id: &str) -> ButtonTheme {
    if id == "update-check" {
        ButtonTheme::Outline
    } else {
        ButtonTheme::Primary
    }
}

fn line() -> gpui::Div {
    div().border_t_1().border_color(white(0.07))
}

fn status_row(view: &View) -> AnyElement {
    let row = row(&i18n(), view, updates::now());
    let color = hex(row.color);
    let action = |(id, key, run): Action, kind| {
        button(id, kind)
            .small(true)
            .glyph(action_glyph(id), 14.)
            .label(tr(key))
            .on_click(move |_, _, cx| run(cx))
    };
    line()
        .relative()
        .flex()
        .items_center()
        .gap(px(12.))
        .min_h(px(64.))
        .px(px(16.))
        .child(
            div()
                .size(px(32.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::with_alpha(color, 0.13))
                .child(svg().path(icon(row.glyph)).size(px(16.)).text_color(color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .text_color(white(0.95))
                        .child(row.title),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(hex(theme::SUBTLE))
                        .child(row.sub),
                ),
        )
        .children(
            row.secondary
                .map(|found| action(found, ButtonTheme::Outline)),
        )
        .children(
            row.primary
                .map(|found| action(found, primary_theme(found.0))),
        )
        .children(row.bar.map(|fraction| {
            div()
                .absolute()
                .left_0()
                .bottom_0()
                .h(px(2.))
                .w(relative(fraction))
                .bg(color)
        }))
        .into_any_element()
}

fn header() -> AnyElement {
    let kind = match self_update::current_install() {
        InstallKind::AppImage => "updates.install_appimage",
        InstallKind::Flatpak => "updates.install_flatpak",
        InstallKind::Arch => "updates.install_arch",
        InstallKind::Deb => "updates.install_deb",
        InstallKind::Source => "updates.install_source",
    };
    let upstream = include_str!("../../../../../VERSION").trim();
    let link = |id: &'static str, glyph: &'static str, key: &str, url: String| {
        title(
            div()
                .id(id)
                .size(px(32.))
                .rounded(px(8.))
                .border_1()
                .border_color(white(0.1))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tab_index(0)
                .focus_visible(crate::components::focus::focus_ring)
                .hover(|s| s.bg(white(0.08)))
                .child(
                    svg()
                        .path(icon(glyph))
                        .size(px(16.))
                        .text_color(white(0.85)),
                )
                .on_click(move |_, _, _| open_external(&url)),
            tr(key),
        )
    };
    div()
        .flex()
        .items_center()
        .gap(px(14.))
        .p(px(16.))
        .child(img(ICON.clone()).size(px(52.)).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(20.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(white(0.95))
                                .child("Hydra+"),
                        )
                        .child(self_update::installed_label().to_string()),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(hex(theme::SUBTLE))
                        .child(format!("{} · Hydra {upstream}", tr(kind))),
                ),
        )
        .child(link(
            "about-github",
            "brand-github",
            "updates.github",
            REPOSITORY.into(),
        ))
        .child(link(
            "about-releases",
            "download",
            "updates.releases",
            format!("{REPOSITORY}/releases"),
        ))
        .child(link(
            "about-licenses",
            "law-14",
            "updates.licenses",
            format!("{REPOSITORY}/blob/hydraplus/LICENSE"),
        ))
        .into_any_element()
}

fn entry(release: &Release, installed: BuildLabel, last: bool) -> AnyElement {
    let tag = if release.label > installed {
        Some((
            tr("updates.new"),
            theme::with_alpha(hex(TEAL), 0.18),
            hex(0x4fd8bf),
        ))
    } else if release.label == installed {
        Some((tr("updates.installed"), white(0.1), white(0.85)))
    } else {
        None
    };
    let dot = if release.label > installed {
        hex(TEAL)
    } else {
        hex(0x55585f)
    };
    let section = |Section { title, lines }: Section| {
        div()
            .flex()
            .gap(px(10.))
            .child(
                div()
                    .w(px(110.))
                    .flex_none()
                    .text_color(hex(theme::SUBTLE))
                    .child(title),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .children(lines.into_iter().map(|line| div().child(line))),
            )
    };
    div()
        .flex()
        .gap(px(14.))
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .pt(px(6.))
                .child(div().size(px(9.)).rounded_full().bg(dot))
                .when(!last, |d| d.child(div().flex_1().w(px(1.)).bg(white(0.1)))),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .pb(px(18.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(white(0.95))
                                .child(release.label.to_string()),
                        )
                        .children(tag.map(|(text, back, front)| {
                            div()
                                .px(px(8.))
                                .rounded_full()
                                .bg(back)
                                .text_size(px(11.))
                                .text_color(front)
                                .child(text)
                        })),
                )
                .children(
                    self_update::whats_new(&release.notes)
                        .into_iter()
                        .map(section),
                ),
        )
        .into_any_element()
}

impl About {
    fn open_notes(&mut self, cx: &mut Context<Self>) {
        if updates::view().releases.is_empty() {
            updates::check();
        }
        self.notes = Some(ModalAnim::opening());
        cx.notify();
    }

    fn close_notes(&mut self, cx: &mut Context<Self>) {
        if let Some(anim) = self.notes.as_mut() {
            anim.close();
        }
        cx.notify();
    }

    fn notes_layer(
        &mut self,
        view: &View,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let now = Instant::now();
        if self.notes.as_ref().is_some_and(|anim| anim.done(now)) {
            self.notes = None;
        }
        let anim = self.notes.as_ref()?;
        if anim.running(now) {
            window.request_animation_frame();
        }
        if !self.focus.contains_focused(window, cx) && !anim.closing {
            window.focus(&self.focus, cx);
        }
        let installed = self_update::installed_label();
        let count = view.releases.len();
        let body = div()
            .flex()
            .flex_col()
            .when(count == 0, |d| {
                d.child(row(&i18n(), view, updates::now()).title)
            })
            .children(
                view.releases
                    .iter()
                    .enumerate()
                    .map(|(index, release)| entry(release, installed, index + 1 == count)),
            )
            .into_any_element();
        let weak = cx.entity().downgrade();
        let frame = modal_frame_sized(
            "update-notes",
            ModalSpec {
                title: tr("updates.whats_new"),
                description: None,
                large: false,
                no_padding: false,
                count: None,
            },
            Some(600.),
            anim,
            now,
            body,
            move |_, cx| {
                let _ = weak.update(cx, |page, cx| page.close_notes(cx));
            },
        );
        let layer = div()
            .size_full()
            .key_context("UpdateNotes")
            .track_focus(&self.focus)
            .on_action(cx.listener(|page: &mut About, _: &CloseNotes, _, cx| page.close_notes(cx)))
            .child(frame)
            .into_any_element();
        Some(crate::overlay::window_layer(
            window,
            crate::overlay::priority::MODAL,
            layer,
        ))
    }
}

impl gpui::Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = updates::view();
        let checking = updates::checking_enabled();
        let notes = self.notes_layer(&view, window, cx);
        let setting = line()
            .flex()
            .items_center()
            .justify_between()
            .h(px(48.))
            .px(px(16.))
            .child(tr("updates.check_for_updates"))
            .child(
                switch("update-checking", checking, false).on_click(move |_, _, cx| {
                    updates::set_checking(!checking, cx);
                }),
            );
        let news = line()
            .id("update-whats-new")
            .flex()
            .items_center()
            .justify_between()
            .h(px(48.))
            .px(px(16.))
            .cursor_pointer()
            .tab_index(0)
            .focus_visible(crate::components::focus::focus_ring)
            .hover(|s| s.bg(white(0.04)))
            .child(tr("updates.whats_new"))
            .child(
                svg()
                    .path(icon("chevron-right"))
                    .size(px(15.))
                    .text_color(white(0.7)),
            )
            .on_click(cx.listener(|page: &mut About, _, _, cx| page.open_notes(cx)));
        div()
            .child(
                div()
                    .w_full()
                    .rounded(px(14.))
                    .border_1()
                    .border_color(white(0.09))
                    .overflow_hidden()
                    .child(header())
                    .child(status_row(&view))
                    .child(setting)
                    .child(news),
            )
            .children(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const EVERY: [Status; 14] = [
        Status::Idle,
        Status::Checking,
        Status::Unreachable,
        Status::UpToDate,
        Status::Available,
        Status::Downloading,
        Status::Verifying,
        Status::Paused,
        Status::Waiting,
        Status::Ready,
        Status::Mismatch,
        Status::Failed,
        Status::DidNotStart,
        Status::NeedsPackage,
    ];

    fn shown(status: Status) -> View {
        View {
            status,
            latest: BuildLabel::parse("v9.8.7"),
            ..View::default()
        }
    }

    fn buttons(status: Status) -> [Option<&'static str>; 2] {
        let row = row(&I18n::new("en"), &shown(status), 0);
        [row.secondary, row.primary].map(|action| action.map(|(id, _, _)| id))
    }

    #[test]
    fn a_running_download_can_be_paused_and_a_stopped_one_cancelled() {
        assert_eq!(buttons(Status::Downloading), [Some("update-pause"), None]);
        assert_eq!(
            buttons(Status::Paused),
            [Some("update-cancel"), Some("update-resume")]
        );
        assert_eq!(
            buttons(Status::Waiting),
            [Some("update-cancel"), Some("update-retry")]
        );
    }

    #[test]
    fn nothing_can_be_pressed_while_checking() {
        for status in [Status::Checking, Status::Verifying] {
            assert_eq!(buttons(status), [None, None], "{status:?}");
        }
    }

    #[test]
    fn every_resting_state_offers_the_next_step() {
        for (status, next) in [
            (Status::Idle, "update-check"),
            (Status::Unreachable, "update-check"),
            (Status::UpToDate, "update-check"),
            (Status::Available, "update-start"),
            (Status::Ready, "update-restart"),
            (Status::Mismatch, "update-again"),
            (Status::Failed, "update-again"),
            (Status::DidNotStart, "update-again"),
            (Status::NeedsPackage, "update-releases"),
        ] {
            assert_eq!(buttons(status), [None, Some(next)], "{status:?}");
        }
    }

    #[test]
    fn the_new_version_is_named() {
        for status in [
            Status::Available,
            Status::Downloading,
            Status::Ready,
            Status::DidNotStart,
            Status::NeedsPackage,
        ] {
            for language in ["en", "pt-BR"] {
                let title = row(&I18n::new(language), &shown(status), 0).title;
                assert!(title.contains("v9.8.7"), "{status:?} {language}: {title}");
            }
        }
    }

    #[test]
    fn progress_shows_speed_and_time_left_once_known() {
        let text = I18n::new("en");
        let mut view = View {
            done: 1_500_000,
            total: 21_500_000,
            ..shown(Status::Downloading)
        };
        assert_eq!(row(&text, &view, 0).sub, "1.5 of 22 MB");
        view.speed = 4_000_000;
        assert_eq!(
            row(&text, &view, 0).sub,
            "1.5 of 22 MB · 4.0 MB/s · 5 s left"
        );
        view.status = Status::Waiting;
        view.retry_in = 8;
        assert_eq!(
            row(&text, &view, 0).sub,
            "1.5 of 22 MB saved · retrying in 8 s"
        );
    }

    #[test]
    fn long_waits_are_told_in_minutes_and_days() {
        let text = I18n::new("en");
        let mut view = View {
            total: 9_000_000,
            speed: 10_000,
            ..shown(Status::Downloading)
        };
        assert!(row(&text, &view, 0).sub.ends_with(" · 15 min left"));
        view.speed = 1_000;
        assert!(row(&text, &view, 0).sub.ends_with(" · 3 h left"));
        view.status = Status::Waiting;
        view.retry_in = 90;
        assert!(row(&text, &view, 0).sub.ends_with("retrying in 2 min"));
        let at = 1_000_000;
        for (hours, told) in [
            (23, "Checked 23 h ago"),
            (24, "Checked 1 day ago"),
            (47, "Checked 1 day ago"),
            (72, "Checked 3 days ago"),
        ] {
            assert_eq!(checked(&text, Some(at), at + hours * 3600), told);
        }
    }

    #[test]
    fn only_an_urgent_step_is_a_white_button_and_each_has_an_icon() {
        for status in EVERY {
            let row = row(&I18n::new("en"), &shown(status), 0);
            for (id, _, _) in row.secondary.into_iter().chain(row.primary) {
                assert!(!action_glyph(id).is_empty(), "{id}");
            }
            if let Some((id, _, _)) = row.primary {
                assert_eq!(
                    primary_theme(id) == ButtonTheme::Outline,
                    id == "update-check"
                );
            }
        }
    }

    #[test]
    fn the_last_check_is_told_in_whole_hours() {
        let text = I18n::new("en");
        let at = 1_000_000;
        assert_eq!(checked(&text, None, at), "");
        assert_eq!(checked(&text, Some(at), at - 60), "Checked just now");
        assert_eq!(checked(&text, Some(at), at + 3599), "Checked just now");
        assert_eq!(checked(&text, Some(at), at + 3600), "Checked 1 h ago");
        assert_eq!(checked(&text, Some(at), at + 7199), "Checked 1 h ago");
        assert_eq!(checked(&text, Some(at), at + 7200), "Checked 2 h ago");
    }

    proptest! {
        #[test]
        fn the_bar_stays_inside_the_row(
            status in prop::sample::select(EVERY.to_vec()),
            done in any::<u64>(),
            total in prop_oneof![Just(0), any::<u64>()],
            speed in any::<u64>(),
        ) {
            let view = View { done, total, speed, ..shown(status) };
            if let Some(bar) = row(&I18n::new("en"), &view, 0).bar {
                prop_assert!((0.0..=1.0).contains(&bar), "{bar}");
            }
        }

        #[test]
        fn the_bar_shows_the_part_that_is_done(total in 1u64..1_000_000_000, part in 0.0f64..=1.0) {
            let done = (total as f64 * part) as u64;
            for status in [Status::Downloading, Status::Paused, Status::Waiting] {
                let view = View { done, total, ..shown(status) };
                let bar = row(&I18n::new("en"), &view, 0).bar.unwrap();
                prop_assert!((f64::from(bar) - done as f64 / total as f64).abs() < 1e-6);
            }
        }
    }
}

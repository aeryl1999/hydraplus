use std::ops::Range;

use gpui::prelude::*;
use gpui::{
    App, Context, Entity, HighlightStyle, InteractiveText, SharedString, StyledText, Subscription,
    UnderlineStyle, Window, div, px,
};
use gpui_elements::editable_text::actions::Enter;
use gpui_elements::editable_text::{EditableTextState, TextChanged};
use hydra_core::steamgriddb::{
    BANNER_PREFERENCE, BANNER_WIDTHS, KEY_PAGE, KeyError, PREFERENCE, SteamGridDb, banner_width,
    saved_key,
};
use serde_json::{Map, json};

use crate::app::{self, tr};
use crate::components::compact::{self, bar, lead};
use crate::components::select::{Select, SelectLook, SelectOption};
use crate::components::text_field::{FieldTheme, eye_button, field, text_state};
use crate::components::{ButtonTheme, button, title_tip};
use crate::services::{external::open_external, prefs};
use crate::theme::{self, hex};
use crate::ui_thread;

const FIELD_WIDTH: f32 = 260.;
const TEXT_WIDTH: f32 = 200.;
const SIZES: [&str; 3] = [
    "1600 × 650 (900p)",
    "1920 × 620 (1080p)",
    "3840 × 1240 (4K)",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Idle,
    Checking,
    Failed(KeyError),
}

#[derive(Debug, Default, PartialEq)]
struct View {
    error: Option<&'static str>,
    is_red: bool,
    can_edit: bool,
    can_save: bool,
}

fn view(status: Status, text: &str) -> View {
    let is_free = status != Status::Checking;
    View {
        error: match status {
            Status::Failed(KeyError::Invalid) => Some("steam_import.griddb_invalid"),
            Status::Failed(KeyError::Unreachable) => Some("steam_import.griddb_unreachable"),
            _ => None,
        },
        is_red: status == Status::Failed(KeyError::Invalid),
        can_edit: is_free,
        can_save: is_free && !text.trim().is_empty(),
    }
}

fn linked(text: &str) -> (String, Range<usize>) {
    let (before, rest) = text.split_once("<0>").unwrap_or((text, ""));
    let (link, after) = rest.split_once("</0>").unwrap_or((rest, ""));
    let range = before.len()..before.len() + link.len();
    (format!("{before}{link}{after}"), range)
}

pub struct KeyRow {
    key: Entity<EditableTextState>,
    status: Status,
    is_visible: bool,
    size: Select,
    _typed: Subscription,
}

struct RowGlobal(Entity<KeyRow>);

impl gpui::Global for RowGlobal {}

pub fn entity(cx: &mut App) -> Entity<KeyRow> {
    if let Some(row) = cx.try_global::<RowGlobal>() {
        return row.0.clone();
    }
    let row = cx.new(|cx| {
        let key = text_state(cx);
        let _typed = cx.subscribe(&key, |row: &mut KeyRow, _, _: &TextChanged, cx| {
            if matches!(row.status, Status::Failed(_)) {
                row.status = Status::Idle;
            }
            cx.notify();
        });
        KeyRow {
            key,
            status: Status::Idle,
            is_visible: false,
            size: Select::compact(),
            _typed,
        }
    });
    cx.set_global(RowGlobal(row.clone()));
    row
}

fn fill_library() {
    ui_thread::spawn(
        "steamgriddb-library",
        || {
            hydra_cloud_save::lower_priority();
            let db = app::db();
            SteamGridDb::saved(&db, hydra_store::http_client())
                .map_or(0, |client| client.fill_library(&db))
        },
        |filled, cx| {
            if filled > 0 {
                crate::shell::reload_library(cx);
            }
        },
    );
}

impl KeyRow {
    fn save(&mut self, cx: &mut Context<Self>) {
        let key = self.key.read(cx).as_str().trim().to_string();
        if !view(self.status, &key).can_save {
            return;
        }
        self.status = Status::Checking;
        cx.notify();
        let row = cx.entity();
        ui_thread::spawn(
            "steamgriddb-key",
            move || {
                let checked = SteamGridDb::new(hydra_store::http_client(), &key).check(&app::db());
                checked.map(|()| key)
            },
            move |checked, cx| {
                let status = match checked {
                    Ok(key) => {
                        prefs::update(Map::from_iter([(PREFERENCE.into(), json!(key))]), cx);
                        fill_library();
                        Status::Idle
                    }
                    Err(error) => Status::Failed(error),
                };
                row.update(cx, |row, cx| {
                    if status == Status::Idle {
                        row.key.update(cx, |key, cx| key.emplace("", cx));
                        row.is_visible = false;
                    }
                    row.status = status;
                    cx.notify();
                });
            },
        );
    }

    fn render_size(&self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let options = BANNER_WIDTHS
            .iter()
            .zip(SIZES)
            .map(|(width, label)| SelectOption::new(width.to_string(), label))
            .collect::<Vec<_>>();
        let look = SelectLook {
            fit_content: true,
            disabled: false,
        };
        let size = self.size.render_with(
            "steamgriddb-size",
            &options,
            &banner_width(&app::db()).to_string(),
            false,
            look,
            window,
            cx,
            |row: &mut Self| &mut row.size,
            |_: &mut Self, value, _, cx| {
                if let Ok(width) = value.parse::<u64>() {
                    prefs::update(
                        Map::from_iter([(BANNER_PREFERENCE.into(), json!(width))]),
                        cx,
                    );
                    cx.notify();
                }
            },
        );
        bar()
            .child(lead("screen-full"))
            .py(px(6.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(tr("steam_import.griddb_size"))
                    .child(compact::hint(tr("steam_import.griddb_size_text")).mt_0()),
            )
            .child(div().flex_none().child(size))
    }

    fn render_form(&self, view: &View, text: &str, cx: &mut Context<Self>) -> gpui::Div {
        let row = cx.entity().downgrade();
        let eye = eye_button("steamgriddb-eye", self.is_visible, move |_, cx| {
            let _ = row.update(cx, |row, cx| {
                row.is_visible = !row.is_visible;
                cx.notify();
            });
        })
        .py(px(5.));
        let eye = if self.is_visible {
            eye
        } else {
            title_tip::title(eye, tr("steam_import.griddb_show"))
        };
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .w(px(FIELD_WIDTH))
                    .capture_action(cx.listener(|row, _: &Enter, _, cx| {
                        cx.stop_propagation();
                        row.save(cx);
                    }))
                    .child(
                        field(
                            "steamgriddb-key",
                            &self.key,
                            tr("steam_import.griddb_placeholder"),
                            FieldTheme::Primary,
                            (!self.is_visible && !text.is_empty()).then(|| text.chars().count()),
                            view.can_edit,
                            view.is_red,
                        )
                        .h(px(28.))
                        .min_h(px(28.))
                        .rounded(px(6.))
                        .pr(px(0.))
                        .child(eye),
                    ),
            )
            .child(
                button("steamgriddb-save", ButtonTheme::Outline)
                    .small(true)
                    .glyph("check", 14.)
                    .label(tr(if view.can_edit {
                        "steam_import.griddb_save"
                    } else {
                        "steam_import.griddb_checking"
                    }))
                    .disabled(!view.can_save)
                    .on_click(cx.listener(|row, _, _, cx| row.save(cx))),
            )
    }
}

fn render_saved() -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(16.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(theme::SMALL_SIZE))
                .child(compact::glyph("check-circle-fill"))
                .child(tr("steam_import.griddb_saved")),
        )
        .child(
            button("steamgriddb-remove", ButtonTheme::Outline)
                .small(true)
                .glyph("trash-14", 14.)
                .label(tr("steam_import.griddb_remove"))
                .on_click(|_, _, cx| {
                    prefs::remove(&[PREFERENCE], cx);
                    cx.refresh_windows();
                }),
        )
}

fn render_help() -> InteractiveText {
    let (text, link) = linked(&tr("steam_import.griddb_text"));
    let underline = HighlightStyle {
        underline: Some(UnderlineStyle {
            thickness: px(1.),
            ..Default::default()
        }),
        ..Default::default()
    };
    let styled =
        StyledText::new(SharedString::from(text)).with_highlights([(link.clone(), underline)]);
    InteractiveText::new("steamgriddb-help", styled)
        .on_click(vec![link], |_, _, _| open_external(KEY_PAGE))
}

impl Render for KeyRow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let text = self.key.read(cx).as_str().to_string();
        let view = view(self.status, &text);
        let note = compact::hint("").mt_0();
        let note = match view.error {
            Some(error) => note.text_color(hex(theme::ERROR)).child(tr(error)),
            None => note.child(render_help()),
        };
        let is_saved = saved_key(&app::db()).is_some();
        let controls = if is_saved {
            render_saved()
        } else {
            self.render_form(&view, &text, cx)
        };
        let key = bar().child(lead("image")).py(px(6.)).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_grow(1.)
                        .flex_shrink(1.)
                        .flex_basis(px(TEXT_WIDTH))
                        .min_w_0()
                        .child(tr("steam_import.griddb_group"))
                        .child(note),
                )
                .child(controls.flex_none()),
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(key)
            .when(is_saved, |rows| rows.child(self.render_size(window, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hydra_i18n::I18n;
    use proptest::prelude::*;

    const FAILED: [Status; 2] = [
        Status::Failed(KeyError::Invalid),
        Status::Failed(KeyError::Unreachable),
    ];

    #[test]
    fn nothing_can_change_while_a_key_is_checked() {
        let view = view(Status::Checking, "key");
        assert_eq!((view.can_edit, view.can_save), (false, false));
        assert_eq!(view.error, None);
    }

    #[test]
    fn only_a_wrong_key_marks_the_field() {
        let [wrong, offline] = FAILED.map(|status| view(status, "key"));
        assert_eq!(wrong.error, Some("steam_import.griddb_invalid"));
        assert_eq!(offline.error, Some("steam_import.griddb_unreachable"));
        assert_eq!((wrong.is_red, offline.is_red), (true, false));
        assert!(wrong.can_save && offline.can_save && wrong.can_edit);
    }

    #[test]
    fn the_help_text_links_one_word_in_each_language() {
        for (language, word) in [("en", "here"), ("pt-BR", "aqui")] {
            let (text, link) = linked(&I18n::new(language).t("steam_import.griddb_text"));
            assert_eq!(&text[link], word);
            assert!(!text.contains('<'));
        }
    }

    proptest! {
        #[test]
        fn blank_text_is_never_saved(text in "[ \t]{0,5}") {
            for status in [Status::Idle, FAILED[0], FAILED[1]] {
                prop_assert!(!view(status, &text).can_save);
                let typed = format!("{text}k");
                prop_assert!(view(status, &typed).can_save);
            }
        }
    }
}

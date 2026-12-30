use std::path::{Path, PathBuf};

use gpui::{AnyElement, App, IntoElement, ParentElement, SharedString, Styled, Window, div, px};

use super::section::{header_return, settings_section, text};
use crate::app::tr;
use crate::big_picture::components::button::{Button, Variant};
use crate::big_picture::components::checkbox::Checkbox;
use crate::big_picture::components::dropdown_select::{DropdownOption, DropdownSelect};
use crate::big_picture::components::focus_rows::FocusRows;
use crate::big_picture::modals::file_explorer::FileExplorerOptions;
use crate::big_picture::nav::{self, Handler, elements::Group};
use crate::big_picture::theme;
use crate::custom_theme::settings as custom_theme;
use crate::saves::choices;
use crate::services::steam_import::{self, SyncAccess};

pub const FOLDER_ID: &str = "hydra-plus-saves-folder";
const TIMER_ID: &str = "hydra-plus-saves-timer";
const KEEP_ID: &str = "hydra-plus-saves-keep";
const FILES_ID: &str = "hydra-plus-saves-settings-files";
const IMPORT_ID: &str = "hydra-plus-steam-import";
const SYNC_ID: &str = "hydra-plus-steam-sync";
const SOUND_ID: &str = "hydra-plus-sound";
const DEFAULT_SOUND_ID: &str = "hydra-plus-sound-default";
const PLAY_ID: &str = "hydra-plus-sound-play";
const VOLUME_ID: &str = "hydra-plus-sound-volume";

pub(in crate::big_picture) fn row(id: &'static str, items: Vec<AnyElement>) -> AnyElement {
    div()
        .relative()
        .flex()
        .items_end()
        .gap(px(theme::spacing(4.)))
        .w_full()
        .child(nav::elements::region_probe(id))
        .children(items)
        .into_any_element()
}

pub(in crate::big_picture) fn stack(items: Vec<AnyElement>) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::spacing(4.)))
        .w_full()
        .children(items)
        .into_any_element()
}

fn pick(
    title: SharedString,
    initial: Option<PathBuf>,
    formats: Option<&[&str]>,
    done: impl Fn(PathBuf, &mut App) + 'static,
    cx: &mut App,
) {
    let Some(root) = crate::big_picture::root() else {
        return;
    };
    let filters = formats
        .map(|f| {
            vec![hydra_core::file_explorer::FileFilter {
                name: title.to_string(),
                extensions: f.iter().map(|f| f.to_string()).collect(),
            }]
        })
        .unwrap_or_default();
    root.update(cx, |root, cx| {
        root.pages.settings.file_picker.open(
            FileExplorerOptions {
                title,
                initial_path: initial.map(|p| p.to_string_lossy().into_owned()),
                filters,
                select_directory: formats.is_none(),
                select_file_and_directory: false,
                on_select: std::rc::Rc::new(move |path, cx| {
                    if let Some(root) = crate::big_picture::root() {
                        root.update(cx, |root, cx| {
                            root.pages.settings.file_picker.close();
                            cx.notify();
                        });
                    }
                    done(PathBuf::from(&*path), cx);
                }),
            },
            cx,
        );
        cx.notify();
    });
}

pub fn choose_folder(current: Option<PathBuf>, cx: &mut App) {
    let start = current
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    pick(
        tr("saves.choose_folder"),
        start,
        None,
        crate::saves::use_or_create_folder,
        cx,
    );
}

pub(in crate::big_picture) fn options(choices: Vec<(String, SharedString)>) -> Vec<DropdownOption> {
    choices
        .into_iter()
        .map(|(value, label)| DropdownOption::new(value, label))
        .collect()
}

pub fn render(width: f32, window: &mut Window, cx: &App) -> AnyElement {
    let settings = crate::saves::general(cx);
    let folder = settings.folder.clone();
    let access = steam_import::sync_access();
    let own_sound = custom_theme::sound_name();
    let ready = access == SyncAccess::Ready;

    let mut rows = vec![vec![FOLDER_ID]];
    if folder.is_some() {
        rows.push(vec![TIMER_ID, KEEP_ID]);
        rows.push(vec![FILES_ID]);
    }
    rows.push(if ready {
        vec![IMPORT_ID, SYNC_ID]
    } else {
        vec![IMPORT_ID]
    });
    rows.push(if own_sound.is_some() {
        vec![SOUND_ID, DEFAULT_SOUND_ID, PLAY_ID]
    } else {
        vec![SOUND_ID, PLAY_ID]
    });
    rows.push(vec![VOLUME_ID]);
    let rows = FocusRows::new(rows, header_return());
    let half = ((width - theme::spacing(4.)) / 2.).max(0.);
    let button = |id: &'static str, label: SharedString| {
        Button::new(id, label)
            .variant(Variant::Secondary)
            .navigation_overrides(rows.overrides(id))
    };

    let saves = Group::vertical("hydra-plus-saves-region").scope(|| {
        let shown = folder.as_ref().map_or_else(
            || tr("saves.folder_none"),
            |f| f.to_string_lossy().into_owned().into(),
        );
        let current = folder.clone();
        let mut items = vec![
            div().child(shown).into_any_element(),
            row(
                "hydra-plus-saves-region",
                vec![
                    button(
                        FOLDER_ID,
                        tr(if folder.is_some() {
                            "saves.change"
                        } else {
                            "saves.choose_folder"
                        }),
                    )
                    .on_click(Handler::new(move |_, cx| {
                        choose_folder(current.clone(), cx)
                    }))
                    .render(window),
                ],
            ),
        ];
        if folder.is_some() {
            let timer = DropdownSelect::new(
                TIMER_ID,
                settings.timer.to_string(),
                options(choices::timers(settings.timer)),
                |value, _, _| {
                    if let Ok(timer) = value.parse() {
                        crate::saves::update_general(move |s| s.timer = timer);
                    }
                },
            )
            .label(tr("saves.timer"))
            .width(half)
            .navigation_overrides(rows.overrides(TIMER_ID))
            .render(window);
            let (value, presets) = choices::keeps(&settings.keep());
            let keep = DropdownSelect::new(KEEP_ID, value, options(presets), |value, _, _| {
                if let Some(keep) = choices::keep_named(value) {
                    crate::saves::update_general(move |s| s.set_keep(keep));
                }
            })
            .label(tr("saves.limit"))
            .width(half)
            .navigation_overrides(rows.overrides(KEEP_ID))
            .render(window);
            items.push(row("hydra-plus-saves-choices", vec![timer, keep]));
            items.push(
                Checkbox::new(FILES_ID, settings.settings_files)
                    .label(tr("saves.settings_files"))
                    .block(true)
                    .navigation_overrides(rows.overrides(FILES_ID))
                    .on_change(|on, _, _| {
                        crate::saves::update_general(move |s| s.settings_files = on)
                    })
                    .render(),
            );
        }
        stack(items)
    });

    let steam = Group::horizontal("hydra-plus-steam-region").scope(|| {
        let importing = steam_import::is_importing();
        let syncing = steam_import::is_syncing_history();
        row(
            "hydra-plus-steam-region",
            vec![
                button(
                    IMPORT_ID,
                    tr(if importing {
                        "steam_import.importing"
                    } else {
                        "steam_import.import"
                    }),
                )
                .loading(importing)
                .on_click(Handler::new(|_, cx| steam_import::import(cx)))
                .render(window),
                button(
                    SYNC_ID,
                    tr(if syncing {
                        "steam_import.history_syncing"
                    } else {
                        "steam_import.history_sync_game"
                    }),
                )
                .loading(syncing)
                .disabled(!ready)
                .on_click(Handler::new(|_, cx| steam_import::sync_history(None, cx)))
                .render(window),
            ],
        )
    });
    let steam_text = format!(
        "{} {}",
        tr("steam_import.text"),
        steam_import::history_note(access)
    );

    let sound = Group::vertical("hydra-plus-sound-region").scope(|| {
        let mut buttons = vec![
            button(SOUND_ID, tr("custom_theme.choose_sound"))
                .on_click(Handler::new(|_, cx| {
                    pick(
                        tr("custom_theme.choose_sound"),
                        None,
                        Some(custom_theme::SOUNDS),
                        |file, cx| custom_theme::set_sound(Some(file), cx),
                        cx,
                    )
                }))
                .render(window),
        ];
        if own_sound.is_some() {
            buttons.push(
                button(DEFAULT_SOUND_ID, tr("custom_theme.use_default_sound"))
                    .on_click(Handler::new(|_, cx| custom_theme::set_sound(None, cx)))
                    .render(window),
            );
        }
        buttons.push(
            button(PLAY_ID, tr("custom_theme.play"))
                .on_click(Handler::new(|_, _| {
                    crate::services::achievements::play_sound()
                }))
                .render(window),
        );
        let volume = custom_theme::volume();
        let levels = choices::volumes(volume)
            .into_iter()
            .map(|v| (v.to_string(), format!("{v}%").into()))
            .collect();
        stack(vec![
            div()
                .child(
                    own_sound
                        .clone()
                        .map_or_else(|| tr("custom_theme.default_sound"), Into::into),
                )
                .into_any_element(),
            row("hydra-plus-sound-region", buttons),
            DropdownSelect::new(
                VOLUME_ID,
                volume.to_string(),
                options(levels),
                |value, _, cx| {
                    if let Ok(volume) = value.parse() {
                        custom_theme::set_volume(volume, cx);
                    }
                },
            )
            .label(tr("custom_theme.volume"))
            .width(half)
            .navigation_overrides(rows.overrides(VOLUME_ID))
            .render(window),
        ])
    });

    div()
        .flex()
        .flex_col()
        .gap(px(theme::spacing(8.)))
        .w_full()
        .child(settings_section(
            &tr("saves.title"),
            text(&tr(if folder.is_some() {
                "saves.folder_text"
            } else {
                "saves.where_text"
            })),
            Some(saves),
        ))
        .child(settings_section(
            &tr("steam_import.title"),
            text(&steam_text),
            Some(steam),
        ))
        .child(settings_section(
            &tr("custom_theme.sound"),
            text(&tr("custom_theme.sound_text")),
            Some(sound),
        ))
        .into_any_element()
}

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, IntoElement, ParentElement, ScrollHandle, SharedString, Styled, Window,
    div, px,
};
use hydra_bp_nav::FocusOverrideTarget;
use hydra_cloud_save::local;
use hydra_cloud_save::model::GameId;
use hydra_core::library::LibraryGame;

use super::{Access, handler, update};
use crate::app::tr;
use crate::big_picture::app::BigPicture;
use crate::big_picture::components::button::{Button, Variant};
use crate::big_picture::components::checkbox::Checkbox;
use crate::big_picture::components::dropdown_select::DropdownSelect;
use crate::big_picture::components::focus_rows::FocusRows;
use crate::big_picture::components::scroll_area::scroll_area;
use crate::big_picture::modals::file_explorer::FileExplorerOptions;
use crate::big_picture::nav::{self, Handler, elements::Group};
use crate::big_picture::pages::settings::hydra_plus::{options, row, stack};
use crate::big_picture::pages::settings::section::{settings_section, text};
use crate::big_picture::theme;
use crate::saves::{self, choices};
use crate::services::steam_import::{self, SyncAccess};

pub(super) const PRIMARY_CONTROL_ID: &str = "game-hydra-plus-settings-primary-control";
const REGION: &str = "game-hydra-plus-settings-tab";
const SCROLL_ID: &str = "game-hydra-plus-settings-scroll";
const FILES_ID: &str = "game-hydra-plus-settings-files";
const TIMER_ID: &str = "game-hydra-plus-timer";
const KEEP_ID: &str = "game-hydra-plus-keep";
const TAKE_ID: &str = "game-hydra-plus-take";
const EXCLUDE_FOLDER_ID: &str = "game-hydra-plus-exclude-folder";
const EXCLUDE_FILE_ID: &str = "game-hydra-plus-exclude-file";
const FOLDER_ADD_ID: &str = "game-hydra-plus-folder-add";
const SYNC_ID: &str = "game-hydra-plus-sync";

#[derive(Default)]
pub(super) struct HydraPlusState {
    scroll: ScrollHandle,
}

fn exclusion_id(index: usize) -> String {
    format!("game-hydra-plus-exclusion-{index}")
}

fn folder_id(index: usize) -> String {
    format!("game-hydra-plus-folder-{index}")
}

fn pick(
    access: Access,
    title: &'static str,
    folder: bool,
    game: GameId,
    done: fn(GameId, PathBuf),
) -> Handler {
    Handler::new(move |_, _| {
        let game = game.clone();
        saves::with_location(game.clone(), move |start, cx| {
            update(access, cx, |m, cx| {
                m.explorer.open(
                    FileExplorerOptions {
                        title: tr(title),
                        initial_path: start.map(|p| p.to_string_lossy().into_owned()),
                        filters: Vec::new(),
                        select_directory: folder,
                        select_file_and_directory: false,
                        on_select: std::rc::Rc::new(move |path, cx| {
                            update(access, cx, |m, _| m.explorer.close());
                            done(game.clone(), PathBuf::from(&*path));
                        }),
                    },
                    cx,
                )
            });
        });
    })
}

fn added(
    name: impl Into<SharedString>,
    id: String,
    rows: &FocusRows,
    after: &'static str,
    window: &mut Window,
    remove: impl Fn() + 'static,
) -> AnyElement {
    let button = Button::new(id.clone(), tr("saves.remove"))
        .variant(Variant::Secondary)
        .navigation_overrides(rows.overrides(&id))
        .on_click(Handler::new(move |window, _| {
            remove();
            nav::set_focus(after, window);
        }))
        .render(window);
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::spacing(4.)))
        .w_full()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(name.into()),
        )
        .child(button)
        .into_any_element()
}

impl HydraPlusState {
    pub(super) fn render(
        &mut self,
        access: Access,
        game: &LibraryGame,
        width: f32,
        window: &mut Window,
        cx: &mut Context<BigPicture>,
    ) -> AnyElement {
        let id = GameId::new(game.shop(), game.object_id());
        let Some((settings, folders)) = saves::big_picture_settings(&id, cx) else {
            return div().into_any_element();
        };
        let own = settings.game(&id);
        let ready = settings.folder.is_some();
        let steam = game.shop() == "steam";
        let connected = steam_import::sync_access();

        let mut rows: Vec<Vec<String>> = vec![vec![PRIMARY_CONTROL_ID.into()]];
        if ready {
            rows.push(vec![FILES_ID.into()]);
            rows.push(if own.off {
                vec![KEEP_ID.into()]
            } else {
                vec![TIMER_ID.into(), KEEP_ID.into()]
            });
            rows.push(vec![TAKE_ID.into()]);
            rows.extend((0..own.exclude.len()).map(|i| vec![exclusion_id(i)]));
            rows.push(vec![EXCLUDE_FOLDER_ID.into(), EXCLUDE_FILE_ID.into()]);
            rows.extend((0..folders.len()).map(|i| vec![folder_id(i)]));
            rows.push(vec![FOLDER_ADD_ID.into()]);
        }
        if steam && connected == SyncAccess::Ready {
            rows.push(vec![SYNC_ID.into()]);
        }
        let rows = FocusRows::new(rows, FocusOverrideTarget::Block);
        let half = ((width - theme::spacing(12.) - theme::spacing(4.)) / 2.).max(0.);
        let button = |id: &'static str, label: &str| {
            Button::new(id, tr(label))
                .variant(Variant::Secondary)
                .navigation_overrides(rows.overrides(id))
        };

        let content = Group::vertical(REGION).generated().scope(|| {
            let mut sections = Vec::new();
            if ready {
                let (off, files) = (own.off, settings.settings_files_of(&id));
                let set = |id: &GameId| {
                    let id = id.clone();
                    move |change: Box<dyn FnOnce(&mut local::GameSettings) + Send>| {
                        saves::update_game(id.clone(), change)
                    }
                };
                let change = set(&id);
                let automatic = Checkbox::new(PRIMARY_CONTROL_ID, !off)
                    .label(tr("saves.automatic"))
                    .block(true)
                    .navigation_overrides(rows.overrides(PRIMARY_CONTROL_ID))
                    .on_change(move |on, _, _| change(Box::new(move |g| g.off = !on)))
                    .render();
                let change = set(&id);
                let files = Checkbox::new(FILES_ID, files)
                    .label(tr("saves.settings_files"))
                    .block(true)
                    .navigation_overrides(rows.overrides(FILES_ID))
                    .on_change(move |on, _, _| {
                        change(Box::new(move |g| g.settings_files = Some(on)))
                    })
                    .render();
                let mut selects = Vec::new();
                if !off {
                    let (value, timers) = choices::game_timers(&settings, &own);
                    let change = set(&id);
                    selects.push(
                        DropdownSelect::new(
                            TIMER_ID,
                            value,
                            options(timers),
                            move |value, _, _| {
                                let timer = value.parse().ok();
                                change(Box::new(move |g| g.timer = timer));
                            },
                        )
                        .label(tr("saves.timer"))
                        .width(half)
                        .navigation_overrides(rows.overrides(TIMER_ID))
                        .render(window),
                    );
                }
                let (value, keeps) = choices::game_keeps(&settings, &own);
                let change = set(&id);
                selects.push(
                    DropdownSelect::new(KEEP_ID, value, options(keeps), move |value, _, _| {
                        let keep = choices::keep_named(value);
                        if keep.is_some() || value == choices::GLOBAL {
                            change(Box::new(move |g| g.set_keep(keep)));
                        }
                    })
                    .label(tr("saves.limit"))
                    .width(half)
                    .navigation_overrides(rows.overrides(KEEP_ID))
                    .render(window),
                );
                let taken = id.clone();
                let take = button(TAKE_ID, "saves.take")
                    .on_click(Handler::new(move |_, _| saves::take_now(taken.clone())))
                    .render(window);
                sections.push(settings_section(
                    &tr("saves.group_snapshots"),
                    text(&tr("saves.hotkey")),
                    Some(stack(vec![
                        automatic,
                        files,
                        row("game-hydra-plus-choices", selects),
                        row("game-hydra-plus-take-row", vec![take]),
                    ])),
                ));

                let mut items: Vec<AnyElement> = Vec::new();
                for (i, pattern) in own.exclude.iter().enumerate() {
                    let (game, gone) = (id.clone(), pattern.clone());
                    items.push(added(
                        pattern.clone(),
                        exclusion_id(i),
                        &rows,
                        EXCLUDE_FOLDER_ID,
                        window,
                        move || {
                            let gone = gone.clone();
                            saves::update_game(game.clone(), move |g| {
                                g.exclude.retain(|e| *e != gone)
                            })
                        },
                    ));
                }
                let exclude = [
                    (EXCLUDE_FOLDER_ID, "saves.exclude_folder", true),
                    (EXCLUDE_FILE_ID, "saves.exclude_file", false),
                ]
                .map(|(focus, label, folder)| {
                    button(focus, label)
                        .on_click(pick(access, label, folder, id.clone(), saves::exclude))
                        .render(window)
                });
                items.push(row("game-hydra-plus-exclude-row", exclude.into()));
                sections.push(settings_section(
                    &tr("saves.exclusions"),
                    text(&tr("saves.exclusions_text")),
                    Some(stack(items)),
                ));

                let mut items: Vec<AnyElement> = Vec::new();
                for (i, (raw, path)) in folders.iter().enumerate() {
                    let (game, raw) = (id.clone(), raw.clone());
                    items.push(added(
                        path.clone(),
                        folder_id(i),
                        &rows,
                        FOLDER_ADD_ID,
                        window,
                        move || saves::remove_folder(game.clone(), raw.clone()),
                    ));
                }
                let label = "saves.folder_add";
                let add = button(FOLDER_ADD_ID, label)
                    .on_click(pick(access, label, true, id.clone(), saves::add_folder))
                    .render(window);
                items.push(row("game-hydra-plus-folder-row", vec![add]));
                sections.push(settings_section(
                    &tr("saves.folders"),
                    text(&tr("saves.folders_text")),
                    Some(stack(items)),
                ));
            } else {
                let choose = button(PRIMARY_CONTROL_ID, "saves.choose_folder")
                    .on_click(handler(access, |m, _, cx| {
                        m.close(cx);
                        cx.defer(|cx| {
                            crate::big_picture::navigate("/settings?tab=hydra-plus", cx);
                        });
                    }))
                    .render(window);
                sections.push(settings_section(
                    &tr("saves.group_snapshots"),
                    text(&tr("saves.no_folder")),
                    Some(row("game-hydra-plus-choose-row", vec![choose])),
                ));
            }
            if steam {
                let sync = (connected == SyncAccess::Ready).then(|| {
                    let syncing = steam_import::is_syncing_history();
                    let object_id = id.object_id.clone();
                    let label = if syncing {
                        "steam_import.history_syncing"
                    } else {
                        "steam_import.history_sync_game"
                    };
                    let sync = button(SYNC_ID, label)
                        .loading(syncing)
                        .on_click(Handler::new(move |_, cx| {
                            steam_import::sync_history(Some(object_id.clone()), cx)
                        }))
                        .render(window);
                    row("game-hydra-plus-sync-row", vec![sync])
                });
                sections.push(settings_section(
                    &tr("steam_import.history_group"),
                    text(&steam_import::history_note(connected)),
                    sync,
                ));
            }
            scroll_area(SCROLL_ID, &self.scroll, || {
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(theme::spacing(8.)))
                    .w_full()
                    .p(px(theme::spacing(6.)))
                    .child(nav::elements::region_probe(REGION))
                    .children(sections)
                    .into_any_element()
            })
            .into_any_element()
        });
        div()
            .size_full()
            .min_h_0()
            .child(content)
            .into_any_element()
    }
}

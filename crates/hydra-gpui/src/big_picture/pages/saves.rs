use std::time::Instant;

use gpui::{
    AnyElement, Context, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    ScrollHandle, SharedString, Styled, Window, div, prelude::*, px,
};
use hydra_bp_nav::{FocusDirection, FocusOverrideTarget, FocusOverrides};
use hydra_cloud_save::local::store::Note;
use hydra_cloud_save::model::GameId;
use hydra_core::library::LibraryGame;

use crate::app::{tr, tr_count, tr_with};
use crate::big_picture::app::BigPicture;
use crate::big_picture::components::button::{Button, Variant};
use crate::big_picture::components::context_menu::{self, ContextMenu, ContextMenuItem};
use crate::big_picture::components::empty_state::EmptyState;
use crate::big_picture::components::input::{Input, InputExtras, InputField, InputState};
use crate::big_picture::components::modal::{Modal, ModalMotion, layer_portal};
use crate::big_picture::components::scroll_area::scroll_area;
use crate::big_picture::components::vertical_game_card::{Cover, VerticalGameCard, cover_art};
use crate::big_picture::modals::confirmation::{self, ConfirmationModal};
use crate::big_picture::modals::download_game::DownloadGameModal;
use crate::big_picture::modals::file_explorer::FileExplorerModal;
use crate::big_picture::modals::game_settings::{GameSettingsModal, TabId};
use crate::big_picture::nav::{
    self, Handler,
    elements::{FocusItem, Group},
    layout as ids,
};
use crate::big_picture::pages::library::{art, cards};
use crate::big_picture::theme;
use crate::library::{SaveData, Stat};
use crate::saves::{self, Reload, SnapshotRow, Snapshots};
use crate::ui_thread;

const SCROLL_ID: &str = "page";
const ACTIONS_REGION: &str = "saves-page-actions";
const LIST_REGION: &str = "saves-page-list";
const SCAN_ID: &str = "saves-page-scan";
const FOLDER_ID: &str = "saves-page-folder";
const TAKE_ID: &str = "saves-page-take";
const GAME_SETTINGS_ID: &str = "saves-page-settings";
const NOTE_ID: &str = "saves-page-note";
const NOTE_SAVE_ID: &str = "saves-page-note-save";
const NOTE_CANCEL_ID: &str = "saves-page-note-cancel";
const SETTINGS_PATH: &str = "/settings?tab=hydra-plus";
const CARD_WIDTH: f32 = 200.;

#[derive(Clone, Copy, PartialEq)]
enum Question {
    Restore,
    Delete,
}

struct Asked {
    question: Question,
    row: SnapshotRow,
}

pub struct SavesPage {
    scroll: ScrollHandle,
    data: Option<SaveData>,
    reload: Reload,
    scanning: bool,
    left: Option<String>,
    running: bool,
    restoring: bool,
    menu: Option<(SnapshotRow, (f32, f32))>,
    asked: Option<Asked>,
    asked_motion: ModalMotion,
    noted: Option<SnapshotRow>,
    note_motion: ModalMotion,
    note: Option<InputState>,
    settings: GameSettingsModal,
}

fn settings_access(root: &mut BigPicture) -> &mut GameSettingsModal {
    &mut root.pages.saves.settings
}

fn settings_download_access(root: &mut BigPicture) -> &mut DownloadGameModal {
    &mut root.pages.saves.settings.download_modal
}

fn settings_explorer_access(root: &mut BigPicture) -> &mut FileExplorerModal {
    &mut root.pages.saves.settings.explorer
}

fn handler(f: impl Fn(&mut SavesPage, &mut Window, &mut Context<BigPicture>) + 'static) -> Handler {
    Handler::new(move |window, cx| {
        if let Some(root) = crate::big_picture::root() {
            root.update(cx, |root, cx| {
                f(&mut root.pages.saves, window, cx);
                cx.notify();
            });
        }
    })
}

fn go(path: &'static str) -> Handler {
    Handler::new(move |_, cx| {
        crate::big_picture::navigate(path, cx);
    })
}

fn row_id(id: &str) -> String {
    format!("saves-page-snapshot-{id}")
}

fn card_id(shop: &str, object_id: &str) -> String {
    format!("saves-page-game-{shop}:{object_id}")
}

fn header() -> FocusOverrideTarget {
    FocusOverrideTarget::Region {
        region_id: ids::BIG_PICTURE_HEADER_REGION_ID.into(),
        entry_direction: Some(FocusDirection::Down),
        initial_focus_id: None,
        prefer_remembered_focus: None,
    }
}

fn top(first: Option<&String>) -> FocusOverrides {
    FocusOverrides::new()
        .with(FocusDirection::Up, header())
        .with(
            FocusDirection::Down,
            first.map_or(FocusOverrideTarget::Block, |id| {
                FocusOverrideTarget::item(id)
            }),
        )
}

fn cell(items: &[String], index: usize, columns: usize, above: &str) -> FocusOverrides {
    let item = |i: usize| FocusOverrideTarget::item(&items[i]);
    let last_row = (items.len() - 1) / columns;
    let up = match index.checked_sub(columns) {
        Some(i) => item(i),
        None => FocusOverrideTarget::item(above),
    };
    let down = if index / columns < last_row {
        item((index + columns).min(items.len() - 1))
    } else {
        FocusOverrideTarget::Block
    };
    let right = if index % columns + 1 < columns && index + 1 < items.len() {
        item(index + 1)
    } else {
        FocusOverrideTarget::Block
    };
    let mut overrides = FocusOverrides::new()
        .with(FocusDirection::Up, up)
        .with(FocusDirection::Down, down)
        .with(FocusDirection::Right, right);
    if !index.is_multiple_of(columns) {
        overrides = overrides.with(FocusDirection::Left, item(index - 1));
    }
    overrides
}

fn text(size: f32, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(size))
        .line_height(theme::normal_line_height(size))
        .child(text.into())
}

fn secondary(value: impl Into<SharedString>) -> gpui::Div {
    text(14., value).text_color(theme::text_secondary())
}

fn heading(
    title: SharedString,
    details: Option<SharedString>,
    actions: Vec<AnyElement>,
) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::spacing(8.)))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(theme::spacing(2.)))
                .child(
                    text(28., title)
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::text()),
                )
                .children(details.map(secondary)),
        )
        .child(Group::horizontal(ACTIONS_REGION).scope(|| {
            div()
                .relative()
                .flex()
                .flex_none()
                .gap(px(theme::spacing(4.)))
                .child(nav::elements::region_probe(ACTIONS_REGION))
                .children(actions)
        }))
        .into_any_element()
}

fn library_game(is: impl Fn(&LibraryGame) -> bool) -> Option<LibraryGame> {
    crate::big_picture::library::with_store(|s| {
        s.download_library().iter().find(|g| is(g)).cloned()
    })
}

fn choose_folder(window: &mut Window) -> AnyElement {
    Button::new(FOLDER_ID, tr("saves.choose_folder"))
        .navigation_overrides(top(None))
        .on_click(go(SETTINGS_PATH))
        .render(window)
}

impl SavesPage {
    pub fn new() -> Self {
        SavesPage {
            scroll: ScrollHandle::new(),
            data: None,
            reload: Reload::default(),
            scanning: false,
            left: None,
            running: false,
            restoring: false,
            menu: None,
            asked: None,
            asked_motion: ModalMotion::new(),
            noted: None,
            note_motion: ModalMotion::new(),
            note: None,
            settings: GameSettingsModal::new(
                settings_access,
                settings_download_access,
                settings_explorer_access,
                "sidebar-modal-saves-game-settings",
            ),
        }
    }

    pub fn expire(&mut self) {
        self.reload.expire();
    }

    pub fn location_changed(&mut self) {
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        self.menu = None;
        self.asked = None;
        self.asked_motion.hide_now();
        self.noted = None;
        self.note_motion.hide_now();
        self.expire();
    }

    fn load(&mut self) {
        if !self.reload.start() {
            return;
        }
        ui_thread::spawn("bp-saves", saves::read, |data, cx| {
            if let Some(root) = crate::big_picture::root() {
                root.update(cx, |root, cx| {
                    let page = &mut root.pages.saves;
                    let fresh = page.reload.finish(Instant::now());
                    page.data = Some(data);
                    if !fresh {
                        page.load();
                    }
                    cx.notify();
                });
            }
        });
    }

    fn scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let games = crate::big_picture::library::games();
        let ids = games
            .iter()
            .filter(|g| saves::supports(g.shop()))
            .map(|g| GameId::new(g.shop(), g.object_id()))
            .collect();
        saves::scan_all(ids, |cx| {
            if let Some(root) = crate::big_picture::root() {
                root.update(cx, |root, cx| {
                    root.pages.saves.scanning = false;
                    cx.notify();
                });
            }
        });
    }

    pub fn render(
        &mut self,
        game: Option<(&str, &str)>,
        window: &mut Window,
        cx: &mut Context<BigPicture>,
    ) -> AnyElement {
        art::begin_frame();
        let width = (f32::from(window.viewport_size().width) - 88. - 2. * theme::spacing(16.))
            .max(CARD_WIDTH);
        let region = if game.is_some() {
            ids::SAVES_GAME_PAGE_REGION_ID
        } else {
            ids::SAVES_PAGE_REGION_ID
        };
        let scroll = self.scroll.clone();
        let page = scroll_area(SCROLL_ID, &scroll, || {
            Group::vertical(region).scope(|| {
                let content = match game {
                    Some((shop, object_id)) => self.game(GameId::new(shop, object_id), window, cx),
                    None => self.games(width, window),
                };
                div()
                    .relative()
                    .min_h_full()
                    .bg(theme::background())
                    .flex()
                    .flex_col()
                    .gap(px(theme::spacing(8.)))
                    .pt(px(theme::spacing(24.)))
                    .px(px(theme::spacing(16.)))
                    .pb(px(theme::spacing(12.)))
                    .child(nav::elements::region_probe(region))
                    .children(content)
                    .into_any_element()
            })
        });
        let menu = self.render_menu(window);
        self.render_asked(window);
        self.render_note(window);
        let settings_game = self
            .settings
            .visible()
            .then(|| library_game(|g| self.settings.is_for(g)))
            .flatten();
        let settings = self.settings.render(settings_game.as_ref(), window, cx);
        art::end_frame(window);
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .absolute()
                    .top(px(-theme::HEADER_HEIGHT))
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .child(page),
            )
            .children(menu)
            .children(settings)
            .into_any_element()
    }

    fn games(&mut self, width: f32, window: &mut Window) -> Vec<AnyElement> {
        if self.reload.due(Instant::now()) {
            self.load();
        }
        let library = crate::big_picture::library::games();
        let data = self.data.as_ref();
        let mut games: Vec<(&LibraryGame, &Stat)> = data
            .map(|data| {
                library
                    .iter()
                    .filter_map(|g| {
                        let key = GameId::new(g.shop(), g.object_id()).level_key();
                        Some((g, data.stats.get(&key)?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        games.sort_by(|a, b| b.1.latest.cmp(&a.1.latest));
        let items: Vec<String> = games
            .iter()
            .map(|(g, _)| card_id(g.shop(), g.object_id()))
            .collect();
        if !items.is_empty()
            && let Some(id) = self.left.take()
            && items.contains(&id)
        {
            window.on_next_frame(move |window, _| {
                window.on_next_frame(move |window, _| {
                    nav::set_focus(&id, window);
                });
            });
        }

        let problem = data.and_then(|d| d.problem.as_ref());
        let no_folder = problem.is_some_and(|e| e.contains("local_saves_no_folder"));
        if no_folder {
            return vec![
                EmptyState::new(tr("saves.no_folder"))
                    .icon("floppy-disk")
                    .description(tr("saves.where_text"))
                    .action(choose_folder(window))
                    .render(window),
            ];
        }
        let details = data.filter(|_| problem.is_none()).map(|data| {
            let used: u64 = data.stats.values().map(|s| s.size).sum();
            let free = data.drive.map_or(0, |d| d.free);
            tr_with(
                "saves.storage_used",
                &[
                    ("used", saves::size(used).into()),
                    ("free", saves::size(free).into()),
                ],
            )
        });
        let scan = Button::new(SCAN_ID, tr("saves.scan"))
            .variant(Variant::Secondary)
            .loading(self.scanning)
            .navigation_overrides(top(items.first()))
            .on_click(handler(|page, _, _| page.scan()))
            .render(window);
        let mut content = vec![heading(tr("saves.title"), details, vec![scan])];
        if let Some(problem) = problem {
            content.push(
                text(14., saves::message(problem))
                    .text_color(theme::error())
                    .into_any_element(),
            );
        } else if data.is_some() && games.is_empty() {
            content.push(
                EmptyState::new(tr("saves.empty_title"))
                    .icon("floppy-disk")
                    .description(tr("saves.none"))
                    .render(window),
            );
        }
        if games.is_empty() {
            return content;
        }

        let gap = theme::spacing(4.);
        let columns = (((width + gap) / (CARD_WIDTH + gap)) as usize).max(1);
        let card_w = (width - gap * (columns - 1) as f32) / columns as f32;
        let grid = Group::grid(LIST_REGION).scope(|| {
            let cards: Vec<AnyElement> = games
                .iter()
                .enumerate()
                .map(|(index, (game, stat))| {
                    let overrides = cell(&items, index, columns, SCAN_ID);
                    game_card(game, stat, card_w, overrides, window)
                })
                .collect();
            div()
                .relative()
                .flex()
                .flex_wrap()
                .gap(px(gap))
                .child(nav::elements::region_probe(LIST_REGION))
                .children(cards)
        });
        content.push(grid.into_any_element());
        content
    }

    fn game(
        &mut self,
        id: GameId,
        window: &mut Window,
        cx: &mut Context<BigPicture>,
    ) -> Vec<AnyElement> {
        self.left = Some(card_id(&id.shop, &id.object_id));
        let title: SharedString = crate::big_picture::library::games()
            .iter()
            .find(|g| g.shop() == id.shop && g.object_id() == id.object_id)
            .map_or_else(|| id.object_id.clone(), |g| g.title().to_string())
            .into();
        let list = saves::big_picture_panel(&id, cx).and_then(|p| p.read(cx).snapshots());
        if list.as_ref().is_some_and(|l| !l.folder) {
            return vec![
                EmptyState::new(tr("saves.no_folder"))
                    .icon("floppy-disk")
                    .description(tr("saves.where_text"))
                    .action(choose_folder(window))
                    .render(window),
            ];
        }
        let items: Vec<String> = list
            .iter()
            .flat_map(|l| l.rows.iter().map(|r| row_id(&r.id)))
            .collect();
        let running = crate::services::games::is_running(&id.level_key(), cx);
        self.running = running;
        self.restoring = list.as_ref().is_some_and(|l| l.restoring.is_some());
        let details = list.as_ref().filter(|l| !l.rows.is_empty()).map(|l| {
            tr_count(
                "saves.count",
                l.rows.len() as f64,
                &[("size", saves::size(l.disk_size).into())],
            )
        });
        let settings =
            library_game(|g| g.shop() == id.shop && g.object_id() == id.object_id).map(|game| {
                Button::new(GAME_SETTINGS_ID, tr("saves.window_title"))
                    .variant(Variant::Secondary)
                    .icon("gear", 20.)
                    .navigation_overrides(top(items.first()))
                    .on_click(handler(move |page, _, cx| {
                        page.settings.open_on(TabId::HydraPlus, &game, cx);
                        page.settings
                            .set_restore_focus(Some(GAME_SETTINGS_ID.into()));
                    }))
                    .render(window)
            });
        let take = Button::new(TAKE_ID, tr("saves.take"))
            .icon("floppy-disk", 20.)
            .navigation_overrides(top(items.first()))
            .on_click(Handler::new(move |_, _| saves::take_now(id.clone())))
            .render(window);
        let actions = settings.into_iter().chain([take]).collect();
        let mut content = vec![heading(title, details, actions)];
        let Some(list) = list else {
            return content;
        };
        if let Some(error) = &list.error {
            content.push(
                text(14., error.clone())
                    .text_color(theme::error())
                    .into_any_element(),
            );
        } else if list.rows.is_empty() {
            content.push(
                EmptyState::new(tr("saves.empty_title"))
                    .icon("floppy-disk")
                    .description(tr("saves.none"))
                    .render(window),
            );
        }
        if running && !list.rows.is_empty() {
            content.push(secondary(tr("saves.close_to_restore")).into_any_element());
        }
        if !list.rows.is_empty() {
            content.push(snapshot_list(&list, &items));
        }
        content
    }

    fn open_menu(&mut self, row: SnapshotRow) {
        if self.restoring {
            return;
        }
        let at = nav::item_bounds(&row_id(&row.id)).map_or((0., 0.), |b| {
            (
                f32::from(b.right()) - context_menu::WIDTH,
                f32::from(b.bottom()),
            )
        });
        self.menu = Some((row, at));
        context_menu::opened();
    }

    fn render_menu(&self, window: &mut Window) -> Option<AnyElement> {
        let (row, position) = self.menu.as_ref()?;
        let ask = |question: Question| {
            let row = row.clone();
            handler(move |page, _, _| {
                page.asked = Some(Asked {
                    question,
                    row: row.clone(),
                });
                page.asked_motion = ModalMotion::new();
                page.asked_motion.set_visible(true, Instant::now());
            })
        };
        let mut items = vec![
            ContextMenuItem::new("restore", tr("saves.restore"))
                .icon("clock-counter-clockwise-bold", 20.)
                .disabled(!row.complete || self.running)
                .restore_focus_on_close(false)
                .on_select(ask(Question::Restore)),
        ];
        if row.can_pin {
            let pinned = row.clone();
            items.push(
                ContextMenuItem::new(
                    "pin",
                    tr(if row.note.keep {
                        "saves.unpin"
                    } else {
                        "saves.pin"
                    }),
                )
                .icon_asset("pin", 20.)
                .on_select(Handler::new(move |_, cx| {
                    let note = Note {
                        text: pinned.note.text.clone(),
                        keep: !pinned.note.keep,
                    };
                    saves::with_big_picture_list(cx, |list, _| {
                        list.set_note(pinned.id.clone(), note)
                    });
                })),
            );
        }
        let noted = row.clone();
        items.push(
            ContextMenuItem::new(
                "note",
                tr(if row.note.text.is_empty() {
                    "saves.add_note"
                } else {
                    "saves.edit_note"
                }),
            )
            .icon("pencil-simple", 20.)
            .restore_focus_on_close(false)
            .on_select(handler(move |page, _, cx| {
                page.write_note(noted.clone(), cx)
            })),
        );
        items.push(
            ContextMenuItem::new("delete", tr("saves.delete"))
                .icon("trash", 20.)
                .danger(true)
                .restore_focus_on_close(false)
                .on_select(ask(Question::Delete)),
        );
        Some(
            ContextMenu {
                key: "saves".into(),
                items,
                position: *position,
                on_close: handler(|page, _, _| page.menu = None),
                restore_focus_id: Some(row_id(&row.id)),
            }
            .render(window),
        )
    }

    fn close_asked(&mut self, focus: &str, window: &mut Window) {
        self.asked = None;
        self.asked_motion.hide_now();
        nav::request_focus_when_available(focus, window);
    }

    fn render_asked(&self, window: &mut Window) {
        let Some(asked) = &self.asked else {
            return;
        };
        let restore = asked.question == Question::Restore;
        let id = asked.row.id.clone();
        let row = row_id(&id);
        let after = if restore {
            row.clone()
        } else {
            TAKE_ID.to_string()
        };
        let key = |restoring: &'static str, deleting: &'static str| {
            if restore { restoring } else { deleting }
        };
        let modal = ConfirmationModal {
            layer_id: "saves-page-confirmation".into(),
            title: tr(key("saves.restore_title", "saves.delete_title")),
            description: tr_with(
                key("saves.restore_text", "saves.delete_text"),
                &[("time", asked.row.when.as_ref().into())],
            ),
            confirm_label: tr(key("saves.restore", "saves.delete")),
            cancel_label: tr("saves.cancel"),
            on_close: handler(move |page, window, _| page.close_asked(&row, window)),
            on_confirm: handler(move |page, window, cx| {
                if page.asked.is_none() {
                    return;
                }
                page.close_asked(&after, window);
                let id = id.clone();
                saves::with_big_picture_list(cx, |list, cx| {
                    if restore {
                        list.restore(id, cx);
                    } else {
                        list.delete(id);
                    }
                });
            }),
            loading: false,
            danger: !restore,
            close_on_backdrop: true,
            style: confirmation::style(window),
            power_buttons: false,
        }
        .render(&self.asked_motion, window);
        if let Some(modal) = modal {
            layer_portal(modal);
        }
    }

    fn write_note(&mut self, row: SnapshotRow, cx: &mut Context<BigPicture>) {
        let input = InputState::new(cx);
        input.set_value(&row.note.text, cx);
        {
            let mut info = input.info_mut();
            info.max_length = Some(saves::NOTE_LENGTH);
            info.submit = Some(handler(|page, window, cx| page.save_note(window, cx)));
        }
        self.note = Some(input);
        self.noted = Some(row);
        self.note_motion = ModalMotion::new();
        self.note_motion.set_visible(true, Instant::now());
    }

    fn close_note(&mut self, window: &mut Window) {
        self.note = None;
        self.note_motion.hide_now();
        if let Some(row) = self.noted.take() {
            nav::request_focus_when_available(&row_id(&row.id), window);
        }
    }

    fn save_note(&mut self, window: &mut Window, cx: &mut Context<BigPicture>) {
        let (Some(row), Some(input)) = (&self.noted, &self.note) else {
            return;
        };
        let note = Note {
            text: input
                .value(cx)
                .trim()
                .chars()
                .take(saves::NOTE_LENGTH)
                .collect(),
            keep: row.note.keep,
        };
        let id = row.id.clone();
        saves::with_big_picture_list(cx, |list, _| list.set_note(id, note));
        self.close_note(window);
    }

    fn render_note(&self, window: &mut Window) {
        let (Some(row), Some(input)) = (&self.noted, &self.note) else {
            return;
        };
        let close = handler(|page, window, _| page.close_note(window));
        let cancel = close.clone();
        let modal = Modal {
            layer_id: "saves-page-note-modal".into(),
            title: tr("saves.note"),
            description: Some(row.when.clone()),
            initial_focus_id: Some(NOTE_ID.into()),
            on_close: close,
            close_on_backdrop: true,
            close_on_b: true,
            busy: false,
            style: confirmation::style(window),
            cover_image: None,
        }
        .render(&self.note_motion, window, |window| {
            Group::vertical("saves-page-note-content").scope(|| {
                let field = InputField {
                    input: Input {
                        state: input,
                        focus_id: NOTE_ID,
                        placeholder: tr("saves.note_placeholder"),
                        icon_left: None,
                        navigation_overrides: Some(
                            FocusOverrides::new()
                                .with(
                                    FocusDirection::Down,
                                    FocusOverrideTarget::item(NOTE_SAVE_ID),
                                )
                                .with(FocusDirection::Up, FocusOverrideTarget::Block),
                        ),
                        collapsed: false,
                    },
                    extras: InputExtras::default(),
                }
                .render(window);
                let buttons = Group::horizontal("saves-page-note-actions").scope(|| {
                    div()
                        .relative()
                        .flex()
                        .justify_end()
                        .gap(px(theme::spacing(4.)))
                        .child(nav::elements::region_probe("saves-page-note-actions"))
                        .child(
                            Button::new(NOTE_CANCEL_ID, tr("saves.cancel"))
                                .variant(Variant::Secondary)
                                .on_click(cancel)
                                .render(window),
                        )
                        .child(
                            Button::new(NOTE_SAVE_ID, tr("saves.save"))
                                .on_click(handler(|page, window, cx| page.save_note(window, cx)))
                                .render(window),
                        )
                });
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .gap(px(theme::spacing(4.)))
                    .child(nav::elements::region_probe("saves-page-note-content"))
                    .child(field)
                    .child(buttons)
                    .into_any_element()
            })
        });
        if let Some(modal) = modal {
            layer_portal(modal);
        }
    }
}

fn game_card(
    game: &LibraryGame,
    stat: &Stat,
    width: f32,
    overrides: FocusOverrides,
    window: &mut Window,
) -> AnyElement {
    let id = card_id(game.shop(), game.object_id());
    let focused = nav::is_focus_visible(&id);
    let (cover_w, cover_h) = VerticalGameCard::cover_size(width);
    let scale = window.scale_factor();
    let mut cover = Cover::Placeholder;
    for url in cards::vertical_sources(game) {
        let picture = cover_art(&url, cover_w, cover_h, scale);
        if picture.is_failed() {
            continue;
        }
        cover = picture.image().map_or(Cover::Loading, Cover::Image);
        break;
    }
    let subtitle = format!(
        "{} · {}",
        tr_count("saves.snapshots", stat.count as f64, &[]),
        saves::when(&stat.latest)
    );
    let card = VerticalGameCard::new(
        format!("{id}-card"),
        width,
        game.title().to_string(),
        subtitle,
    )
    .cover(cover)
    .lit(focused)
    .focus_visible(focused)
    .render(window);
    let path = format!(
        "/saves/{}/{}",
        hydra_core::screenshots::feed::encode_component(game.shop()),
        hydra_core::screenshots::feed::encode_component(game.object_id())
    );
    let open = Handler::new(move |_, cx| {
        crate::big_picture::navigate(&path, cx);
    });
    FocusItem::new(id.clone())
        .label(game.title().to_string())
        .navigation_overrides(overrides)
        .primary(open.clone())
        .on_click(open)
        .wrap(
            div()
                .id(ElementId::from(SharedString::from(id)))
                .relative()
                .w(px(width))
                .child(card),
        )
        .into_any_element()
}

fn snapshot_list(list: &Snapshots, items: &[String]) -> AnyElement {
    Group::vertical(LIST_REGION).scope(|| {
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut section: Option<&SharedString> = None;
        for (index, row) in list.rows.iter().enumerate() {
            if section != Some(&row.section) {
                section = Some(&row.section);
                rows.push(
                    secondary(row.section.clone())
                        .when(index > 0, |d| d.pt(px(theme::spacing(4.))))
                        .into_any_element(),
                );
            }
            let restoring = list.restoring.as_ref() == Some(&row.id);
            rows.push(snapshot_row(row, restoring, cell(items, index, 1, TAKE_ID)));
        }
        div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(theme::spacing(2.)))
            .child(nav::elements::region_probe(LIST_REGION))
            .children(rows)
            .into_any_element()
    })
}

fn snapshot_row(row: &SnapshotRow, restoring: bool, overrides: FocusOverrides) -> AnyElement {
    let id = row_id(&row.id);
    let focused = nav::is_focus_visible(&id);
    let mut title = row.when.to_string();
    if !row.note.text.is_empty() {
        title = format!("{title} · \u{201c}{}\u{201d}", row.note.text);
    }
    let open = {
        let row = row.clone();
        handler(move |page, _, _| page.open_menu(row.clone()))
    };
    FocusItem::new(id.clone())
        .label(title.clone())
        .navigation_overrides(overrides)
        .primary(open.clone())
        .on_click(open)
        .wrap(
            div()
                .id(ElementId::from(SharedString::from(id)))
                .relative()
                .flex()
                .items_center()
                .gap(px(theme::spacing(4.)))
                .px(px(theme::spacing(4.)))
                .py(px(theme::spacing(3.)))
                .rounded(px(theme::spacing(2.)))
                .border_1()
                .border_color(if focused {
                    theme::text()
                } else {
                    theme::secondary_border()
                })
                .bg(if focused {
                    theme::secondary()
                } else {
                    theme::surface()
                })
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_w_0()
                        .gap(px(theme::spacing(1.)))
                        .child(
                            text(16., title)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis(),
                        )
                        .child(secondary(row.details.clone()))
                        .when(!row.complete, |d| {
                            d.child(text(14., tr("saves.incomplete")).text_color(theme::alert()))
                        }),
                )
                .children(row.period.clone().map(|p| secondary(p).flex_none()))
                .when(row.note.keep, |d| {
                    d.child(
                        gpui::svg()
                            .path(crate::assets::icon("pin"))
                            .size(px(20.))
                            .flex_none()
                            .text_color(theme::text_secondary()),
                    )
                })
                .when(restoring, |d| {
                    d.child(secondary(tr("saves.restoring")).flex_none())
                })
                .child(crate::big_picture::components::icon(
                    "dots-three-vertical",
                    24.,
                    theme::text(),
                )),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn target(overrides: &FocusOverrides, direction: FocusDirection) -> Option<String> {
        match overrides.get(direction)? {
            FocusOverrideTarget::Item { item_id, .. } => Some(item_id.clone()),
            _ => None,
        }
    }

    proptest! {
        #[test]
        fn down_reaches_the_last_row_and_up_the_button(
            count in 1usize..60, columns in 1usize..9, start in 0usize..60,
        ) {
            let items: Vec<String> = (0..count).map(|i| i.to_string()).collect();
            let start = start % count;
            for (direction, end) in [(FocusDirection::Down, None), (FocusDirection::Up, Some("top"))] {
                let mut at = start;
                let mut left = None;
                for _ in 0..=count {
                    match target(&cell(&items, at, columns, "top"), direction) {
                        Some(id) if id == "top" => { left = Some("top"); break; }
                        Some(id) => at = id.parse().unwrap(),
                        None => break,
                    }
                }
                prop_assert_eq!(left, end);
                if end.is_none() {
                    prop_assert_eq!(at / columns, (count - 1) / columns);
                }
            }
        }
    }
}

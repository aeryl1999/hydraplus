//! A game's snapshots (the Saves page's list, and the game options' Saves
//! category with the game's own settings), and the Saves settings.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FontWeight, Global, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::*, px,
};
use hydra_cloud_save::local::store::{self, Cause, Entry, Kind, Note, Period};
use hydra_cloud_save::local::{self, GameSettings, Settings};
use hydra_cloud_save::model::GameId;

use super::keep::{self, KeepBox};
use super::questions::{self, path_box};
use super::reload::Reload;
use crate::app::{tr, tr_count, tr_with};
use crate::cloud_save::panel::{card, spinner};
use crate::components::checkbox::{check_box, checkbox};
use crate::components::modal::{self, Confirm};
use crate::components::prompt::{self, Prompt};
use crate::components::select::{Select, SelectLook, SelectOption};
use crate::components::{ButtonTheme, button, toast};
use crate::pages::settings::group;
use crate::theme::{self, hex};
use crate::ui_thread;

const NOTE_LENGTH: usize = 300;

#[derive(Default)]
struct Loaded {
    settings: Option<Settings>,
    entries: Vec<Entry>,
    periods: HashMap<String, Period>,
    disk_size: u64,
    /// The locations the user added: as stored, and on this PC.
    folders: Vec<(String, String)>,
    /// Untranslated: it comes from a worker.
    error: Option<hydra_cloud_save::Error>,
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    /// The game options' category: the snapshots and the game's settings.
    Options,
    /// The Saves page's list: the snapshots alone, under the page's hero.
    Page,
    /// The Saves page's window: the game's settings alone.
    Settings,
}

pub struct GameSaves {
    view: View,
    game: Option<GameId>,
    loaded: Option<Loaded>,
    reload: Reload,
    /// The snapshot being restored.
    restoring: Option<String>,
    keep: Entity<KeepBox>,
    timer: Select,
    selected: Option<HashSet<String>>,
    /// The snapshots showing their files.
    open_files: HashSet<String>,
}

pub struct GeneralSaves {
    settings: Settings,
    keep: Entity<KeepBox>,
    timer: Select,
}

struct Panels(
    Entity<GameSaves>,
    Entity<GeneralSaves>,
    Entity<GameSaves>,
    Entity<GameSaves>,
);

impl Global for Panels {}

pub(super) fn install(cx: &mut App) {
    let new = |view, cx: &mut App| GameSaves {
        view,
        game: None,
        loaded: None,
        reload: Reload::default(),
        restoring: None,
        keep: KeepBox::new(cx),
        timer: Select::default(),
        selected: None,
        open_files: HashSet::new(),
    };
    let options = cx.new(|cx| new(View::Options, cx));
    let list = cx.new(|cx| new(View::Page, cx));
    let window = cx.new(|cx| new(View::Settings, cx));
    let general = cx.new(|cx| GeneralSaves {
        settings: Settings::default(),
        keep: KeepBox::new(cx),
        timer: Select::default(),
    });
    cx.set_global(Panels(options, general, list, window));
}

/// Points `entity` at the game and reads it again when what it has is old.
fn show(entity: &Entity<GameSaves>, id: GameId, cx: &mut App) {
    entity.update(cx, |s, cx| {
        if s.game.as_ref() != Some(&id) {
            s.game = Some(id);
            s.loaded = None;
            s.reload.expire();
            s.selected = None;
            s.keep.update(cx, |k, _| k.close());
            s.timer.close();
        }
        if s.reload.due(Instant::now()) {
            s.load(cx);
        }
    });
}

/// The options' Saves category.
pub fn game_panel(shop: &str, object_id: &str, cx: &mut App) -> AnyElement {
    let Some(entity) = cx.try_global::<Panels>().map(|p| p.0.clone()) else {
        return div().into_any_element();
    };
    show(&entity, GameId::new(shop, object_id), cx);
    entity.into_any_element()
}

/// The Saves page's list of the game's snapshots.
pub(super) fn page_panel(id: &GameId, cx: &mut App) -> Option<Entity<GameSaves>> {
    let entity = cx.try_global::<Panels>().map(|p| p.2.clone())?;
    show(&entity, id.clone(), cx);
    Some(entity)
}

/// The game's settings alone, for the Saves page's window.
pub(super) fn settings_view(id: &GameId, cx: &mut App) -> Option<Entity<GameSaves>> {
    let entity = cx.try_global::<Panels>().map(|p| p.3.clone())?;
    show(&entity, id.clone(), cx);
    Some(entity)
}

/// The general settings' group.
pub fn settings_panel(cx: &mut App) -> AnyElement {
    let Some(entity) = cx.try_global::<Panels>().map(|p| p.1.clone()) else {
        return div().into_any_element();
    };
    entity.update(cx, |s, _| s.read());
    entity.into_any_element()
}

/// Something here changed: what shows it reads it again.
pub(super) fn changed(cx: &mut App) {
    let Some((options, general, list, window)) = cx
        .try_global::<Panels>()
        .map(|p| (p.0.clone(), p.1.clone(), p.2.clone(), p.3.clone()))
    else {
        return;
    };
    for panel in [options, list, window] {
        panel.update(cx, |s, cx| {
            if s.game.is_some() {
                s.load(cx);
            }
        });
    }
    general.update(cx, |s, cx| {
        s.read();
        cx.notify();
    });
}

/// The system's folder picker (a worker thread).
pub(super) fn pick_folder() -> Option<PathBuf> {
    pick_folder_in(None)
}

fn pick_folder_in(start: Option<PathBuf>) -> Option<PathBuf> {
    picker(start, |d| d.pick_folder())
}

fn pick_file_in(start: Option<PathBuf>) -> Option<PathBuf> {
    picker(start, |d| d.pick_file())
}

fn picker(
    start: Option<PathBuf>,
    pick: impl FnOnce(crate::services::file_dialog::FileDialog) -> Option<PathBuf>,
) -> Option<PathBuf> {
    // HYDRA_DEV_PICK_FOLDERS answers the dialog in scripted runs
    if let Some(path) = std::env::var_os("HYDRA_DEV_PICK_FOLDERS") {
        return Some(PathBuf::from(path));
    }
    let mut dialog = crate::services::file_dialog::FileDialog::new();
    if let Some(start) = start {
        dialog = dialog.set_directory(start);
    }
    pick(dialog)
}

fn load(game: &GameId) -> Loaded {
    let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
        return Loaded::default();
    };
    let mut loaded = Loaded {
        settings: Some(local::settings(&ctx)),
        ..Loaded::default()
    };
    let read = || -> hydra_cloud_save::Result<(Vec<Entry>, u64)> {
        Ok(match local::open(&ctx)? {
            Some(store) => (store.list(game)?.entries, store.disk_size(game)),
            None => Default::default(),
        })
    };
    match read() {
        Ok((entries, disk_size)) => {
            loaded.entries = entries;
            loaded.disk_size = disk_size;
        }
        Err(error) => loaded.error = Some(error),
    }
    if let Some(settings) = &loaded.settings {
        let keep = settings.keep_of(game);
        if keep.recent != 0 {
            loaded.periods = store::kept(&loaded.entries, &settings.device, &keep, &chrono::Local)
                .into_iter()
                .filter_map(|(id, period)| Some((id, period?)))
                .collect();
        }
    }
    loaded.folders = local::save_folders(&ctx, game).unwrap_or_else(|error| {
        log::warn!("[Saves] the added folders: {error}");
        Vec::new()
    });
    loaded
}

/// Runs `work` on a worker; an error is a toast with `title`.
fn run(
    title: &'static str,
    work: impl FnOnce(&hydra_cloud_save::Ctx) -> hydra_cloud_save::Result<()> + Send + 'static,
) {
    ui_thread::spawn(
        "saves",
        move || match hydra_cloud_save::ctx::try_ctx() {
            Some(ctx) => work(&ctx),
            None => Ok(()),
        },
        move |result, cx| {
            if let Err(error) = result {
                super::failed(title, tr(title), &error, cx);
            }
            changed(cx);
        },
    );
}

fn kind(entry: &Entry) -> SharedString {
    match entry.snapshot.kind {
        Kind::Automatic => tr(match entry.snapshot.cause {
            Some(Cause::Closed) => "saves.kind_automatic",
            Some(Cause::Interval) => "saves.kind_interval",
            Some(Cause::Scan) => "saves.kind_scan",
            None => "saves.kind_unknown",
        }),
        Kind::Manual => tr("saves.kind_manual"),
        Kind::BeforeRestore => match &entry.snapshot.restoring {
            Some(at) => tr_with(
                "saves.kind_before_restore",
                &[("time", super::when(at).as_ref().into())],
            ),
            None => tr("saves.kind_before_a_restore"),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Section {
    Today,
    Week,
    ThisYear,
    Year(i32),
}

fn section(taken: chrono::NaiveDate, today: chrono::NaiveDate) -> Section {
    use chrono::Datelike;
    match (today - taken).num_days() {
        ..=0 => Section::Today,
        1..7 => Section::Week,
        _ if taken.year() == today.year() => Section::ThisYear,
        _ => Section::Year(taken.year()),
    }
}

fn section_of(entry: &Entry) -> Section {
    let taken = chrono::DateTime::parse_from_rfc3339(&entry.snapshot.created_at)
        .unwrap_or_default()
        .with_timezone(&chrono::Local);
    section(taken.date_naive(), chrono::Local::now().date_naive())
}

fn section_name(section: Section) -> SharedString {
    match section {
        Section::Today => tr("saves.section_today"),
        Section::Week => tr("saves.section_week"),
        Section::ThisYear => tr("saves.section_year"),
        Section::Year(year) => year.to_string().into(),
    }
}

fn section_ids(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| !e.note.keep)
        .map(|e| e.snapshot.id.clone())
        .collect()
}

pub(super) const FIT: SelectLook = SelectLook {
    fit_content: true,
    disabled: false,
};

/// Minutes between the snapshots of a running game.
const TIMERS: [u32; 6] = [0, 10, 15, 30, 60, 120];

fn timer_label(minutes: u32) -> SharedString {
    match minutes {
        0 => tr("saves.timer_off"),
        1 => tr("saves.timer_minute"),
        n => tr_with(
            "saves.timer_every",
            &[("minutes", n.to_string().as_str().into())],
        ),
    }
}

/// The choices, with `current` even when it isn't one of ours.
fn timers(current: Option<u32>) -> Vec<SelectOption> {
    let mut values = TIMERS.to_vec();
    if let Some(n) = current.filter(|n| !TIMERS.contains(n)) {
        values.push(n);
        values.sort_unstable();
    }
    values
        .into_iter()
        .map(|n| SelectOption::new(n.to_string(), timer_label(n)))
        .chain([SelectOption::new(CUSTOM, tr("saves.timer_custom"))])
        .collect()
}

/// The timer's last choice: a number of minutes of the user's own.
const CUSTOM: &str = "custom";

/// What the field takes: whole minutes, up to a day.
fn minutes(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|n| (1..=1440).contains(n))
}

/// Asks for the minutes, starting from `current`, and gives them to `save`.
fn ask_minutes(current: u32, save: impl Fn(u32, &mut App) + 'static, cx: &mut App) {
    prompt::show(
        Prompt {
            title: tr("saves.timer"),
            description: Some(tr("saves.timer_custom_text")),
            body: None,
            label: tr("saves.timer_custom_label"),
            placeholder: "45".into(),
            text: if current > 0 {
                current.to_string()
            } else {
                String::new()
            },
            confirm_label: tr("saves.save"),
            confirm_icon: None,
            cancel_label: tr("saves.cancel"),
            max_len: Some(4),
            needs_text: true,
            submit_on_enter: true,
            on_submit: std::rc::Rc::new(move |text, _, cx| {
                let Some(minutes) = minutes(&text) else {
                    prompt::set_error(tr("saves.timer_custom_invalid"), cx);
                    return;
                };
                save(minutes, cx);
                prompt::close(cx);
            }),
        },
        cx,
    );
}

/// The most rows a snapshot's tree draws.
// The rest are counted, not listed; a virtual list if anyone needs them.
const TREE_ROWS: usize = 300;

/// One line of a snapshot's files: a folder, or a file with its size.
#[derive(Debug, PartialEq)]
struct TreeRow {
    depth: usize,
    name: String,
    size: Option<u64>,
}

/// `(location, path under it, bytes)` as a tree: each location, then its
/// folders and files by name.
fn tree<'a>(files: impl Iterator<Item = (&'a str, &'a str, u64)>) -> Vec<TreeRow> {
    let mut paths: Vec<(Vec<&str>, u64)> = files
        .map(|(location, path, size)| {
            let parts = path.split('/').filter(|p| !p.is_empty());
            (std::iter::once(location).chain(parts).collect(), size)
        })
        .collect();
    paths.sort();
    let mut rows = Vec::new();
    let mut folders: Vec<&str> = Vec::new();
    for (parts, size) in &paths {
        let (name, parents) = parts.split_last().expect("the location at least");
        let same = folders
            .iter()
            .zip(parents)
            .take_while(|(a, b)| a == b)
            .count();
        for (depth, folder) in parents.iter().enumerate().skip(same) {
            rows.push(TreeRow {
                depth,
                name: folder.to_string(),
                size: None,
            });
        }
        folders = parents.to_vec();
        rows.push(TreeRow {
            depth: parents.len(),
            name: name.to_string(),
            size: Some(*size),
        });
    }
    rows
}

/// The files a snapshot holds, under its card.
fn file_tree(id: SharedString, entry: &Entry) -> AnyElement {
    let rows = tree(
        entry
            .snapshot
            .files
            .iter()
            .map(|f| (f.raw_path.as_str(), f.relative_path.as_str(), f.size_bytes)),
    );
    let left_out = rows.len().saturating_sub(TREE_ROWS);
    column(2.)
        .id(id)
        .w_full()
        .max_h(px(320.))
        .overflow_y_scroll()
        .pt(px(8.))
        .border_t_1()
        .border_color(theme::border())
        .children(rows.into_iter().take(TREE_ROWS).map(|row| {
            let glyph = if row.size.is_some() {
                "file"
            } else {
                "file-directory"
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .pl(px(16. * row.depth as f32))
                .child(
                    gpui::svg()
                        .path(crate::assets::icon(glyph))
                        .size(px(14.))
                        .flex_none()
                        .text_color(theme::with_alpha(hex(theme::BODY), 0.6)),
                )
                .child(
                    small(row.name)
                        .flex_1()
                        .min_w_0()
                        .text_color(hex(theme::BODY)),
                )
                .children(row.size.map(|size| small(super::size(size)).flex_none()))
        }))
        .when(left_out > 0, |d| {
            d.child(small(tr_count("saves.more_files", left_out as f64, &[])))
        })
        .into_any_element()
}

pub(super) fn column(gap: f32) -> gpui::Div {
    div().flex().flex_col().gap(px(gap))
}

pub(super) fn small(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(theme::SMALL_SIZE))
        .text_color(theme::with_alpha(hex(theme::BODY), 0.7))
        .child(text.into())
}

fn heading(text: SharedString) -> gpui::Div {
    div()
        .font_weight(FontWeight::BOLD)
        .text_color(hex(theme::MUTED))
        .child(text)
}

impl GameSaves {
    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(game) = self.game.clone() else {
            return;
        };
        if !self.reload.start() {
            return;
        }
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "saves-list",
            move || load(&game),
            move |loaded, cx| {
                let _ = weak.update(cx, |s, cx| {
                    // out of date: something changed while it was read
                    if s.reload.finish(Instant::now()) {
                        s.loaded = Some(loaded);
                    } else {
                        s.load(cx);
                    }
                    cx.notify();
                });
            },
        );
    }

    fn update(&self, change: impl FnOnce(&mut GameSettings) + Send + 'static) {
        if let Some(game) = self.game.clone() {
            update_game(game, change);
        }
    }

    fn set_note(&self, id: String, note: Note) {
        if let Some(game) = self.game.clone() {
            run("saves.note_failed", move |ctx| {
                local::set_note(ctx, &game, &id, &note)
            });
        }
    }

    fn edit_note(&self, entry: &Entry, cx: &mut Context<Self>) {
        let weak = cx.entity().downgrade();
        let (id, keep) = (entry.snapshot.id.clone(), entry.note.keep);
        prompt::show(
            Prompt {
                title: tr("saves.note"),
                description: Some(super::when(&entry.snapshot.created_at)),
                body: None,
                label: tr("saves.note_label"),
                placeholder: tr("saves.note_placeholder"),
                text: entry.note.text.clone(),
                confirm_label: tr("saves.save"),
                confirm_icon: None,
                cancel_label: tr("saves.cancel"),
                max_len: Some(NOTE_LENGTH),
                needs_text: false,
                submit_on_enter: true,
                on_submit: std::rc::Rc::new(move |text, _, cx| {
                    let _ = weak.update(cx, |s, _| {
                        s.set_note(
                            id.clone(),
                            Note {
                                text: text.trim().to_string(),
                                keep,
                            },
                        )
                    });
                    prompt::close(cx);
                }),
            },
            cx,
        );
    }

    fn ask_delete(&self, entry: &Entry, cx: &mut Context<Self>) {
        let Some(game) = self.game.clone() else {
            return;
        };
        let id = entry.snapshot.id.clone();
        modal::confirm(
            Confirm::new(
                tr("saves.delete_title"),
                tr_with(
                    "saves.delete_text",
                    &[(
                        "time",
                        super::when(&entry.snapshot.created_at).as_ref().into(),
                    )],
                ),
                tr("saves.delete"),
                tr("saves.cancel"),
                true,
                move |_, _| {
                    run("saves.delete_failed", move |ctx| {
                        local::delete(ctx, &game, &[id])
                    })
                },
            ),
            cx,
        );
    }

    fn ticked(&self) -> Vec<&Entry> {
        let (Some(selected), Some(loaded)) = (&self.selected, &self.loaded) else {
            return Vec::new();
        };
        loaded
            .entries
            .iter()
            .filter(|e| selected.contains(&e.snapshot.id))
            .collect()
    }

    fn tick(&mut self, ids: &[String], on: bool, cx: &mut Context<Self>) {
        if let Some(selected) = self.selected.as_mut() {
            for id in ids {
                if on {
                    selected.insert(id.clone());
                } else {
                    selected.remove(id);
                }
            }
            cx.notify();
        }
    }

    fn ask_delete_ticked(&self, cx: &mut Context<Self>) {
        let ticked = self.ticked();
        let Some(game) = self.game.clone().filter(|_| !ticked.is_empty()) else {
            return;
        };
        let mut text = tr("saves.delete_many_text").to_string();
        let wanted = ticked.iter().filter(|e| !e.prunable()).count();
        if wanted > 0 {
            text = format!(
                "{text} {}",
                tr_count("saves.delete_many_kept", wanted as f64, &[])
            );
        }
        let ids: Vec<String> = ticked.iter().map(|e| e.snapshot.id.clone()).collect();
        let weak = cx.entity().downgrade();
        modal::confirm(
            Confirm::new(
                tr_count("saves.delete_many_title", ids.len() as f64, &[]),
                text.into(),
                tr("saves.delete"),
                tr("saves.cancel"),
                true,
                move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        s.selected = None;
                        cx.notify();
                    });
                    run("saves.delete_failed", move |ctx| {
                        local::delete(ctx, &game, &ids)
                    })
                },
            ),
            cx,
        );
    }

    pub(super) fn selection_bar(&self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        self.selected.as_ref()?;
        let count = self.ticked().len();
        Some(
            div()
                .occlude()
                .flex()
                .items_center()
                .gap(px(8.))
                .p(px(8.))
                .pl(px(16.))
                .rounded(px(12.))
                .border_1()
                .border_color(theme::border())
                .bg(hex(theme::DARK_BACKGROUND))
                .child(
                    div()
                        .mr(px(16.))
                        .text_color(hex(theme::MUTED))
                        .child(tr_count("saves.selected", count as f64, &[])),
                )
                .child(
                    button("saves-select-cancel", ButtonTheme::Outline)
                        .label(tr("saves.cancel"))
                        .on_click(cx.listener(|s: &mut Self, _, _, cx| {
                            s.selected = None;
                            cx.notify();
                        })),
                )
                .child(
                    button("saves-select-delete", ButtonTheme::Danger)
                        .glyph("trash-14", 14.)
                        .label(tr("saves.delete"))
                        .disabled(count == 0 || self.restoring.is_some())
                        .on_click(cx.listener(|s: &mut Self, _, _, cx| s.ask_delete_ticked(cx))),
                ),
        )
    }

    fn sections(&self, running: bool, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let entries = self.loaded.as_ref().map_or(&[][..], |l| &l.entries);
        let mut list = column(16.);
        for (i, group) in entries
            .chunk_by(|a, b| section_of(a) == section_of(b))
            .enumerate()
        {
            let name = section_name(section_of(&group[0]));
            let title: AnyElement = match &self.selected {
                Some(selected) => {
                    let ids = section_ids(group);
                    let on = !ids.is_empty() && ids.iter().all(|id| selected.contains(id));
                    checkbox(
                        SharedString::from(format!("saves-section-{i}")),
                        on,
                        name,
                        ids.is_empty(),
                    )
                    .pl(px(13.))
                    .on_click(cx.listener(move |s: &mut Self, _, _, cx| s.tick(&ids, !on, cx)))
                    .into_any_element()
                }
                None => small(name).into_any_element(),
            };
            let select = (i == 0).then(|| {
                let theme = if self.selected.is_some() {
                    ButtonTheme::Primary
                } else {
                    ButtonTheme::Outline
                };
                crate::components::tooltip::attach(
                    button("saves-select", theme)
                        .small(true)
                        .glyph("list-checks", 16.)
                        .on_click(cx.listener(|s: &mut Self, _, _, cx| {
                            s.selected = match s.selected {
                                Some(_) => None,
                                None => Some(HashSet::new()),
                            };
                            cx.notify();
                        })),
                    "saves-select",
                    tr("saves.select"),
                    crate::components::tooltip::Place::Top,
                )
            });
            list = list.child(
                column(8.)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(title)
                            .children(select),
                    )
                    .children(
                        group
                            .iter()
                            .map(|entry| self.snapshot(entry, running, window, cx)),
                    ),
            );
        }
        list
    }

    fn ask_restore(&self, entry: &Entry, cx: &mut Context<Self>) {
        let id = entry.snapshot.id.clone();
        let weak = cx.entity().downgrade();
        modal::confirm(
            Confirm::new(
                tr("saves.restore_title"),
                tr_with(
                    "saves.restore_text",
                    &[(
                        "time",
                        super::when(&entry.snapshot.created_at).as_ref().into(),
                    )],
                ),
                tr("saves.restore"),
                tr("saves.cancel"),
                false,
                move |_, cx| {
                    let _ = weak.update(cx, |s, cx| s.restore(id, cx));
                },
            ),
            cx,
        );
    }

    fn restore(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(game) = self.game.clone() else {
            return;
        };
        self.restoring = Some(id.clone());
        cx.notify();
        let weak = cx.entity().downgrade();
        ui_thread::spawn(
            "saves-restore",
            move || match hydra_cloud_save::ctx::try_ctx() {
                Some(ctx) => local::restore(&ctx, &game, &id),
                None => Err("local_saves_no_context".into()),
            },
            move |result, cx| {
                let _ = weak.update(cx, |s, _| s.restoring = None);
                match result {
                    Ok(0) => toast::success(tr("saves.restored"), cx),
                    Ok(left_out) => {
                        toast::warning(tr_count("saves.restored_without", left_out as f64, &[]), cx)
                    }
                    Err(error) => {
                        super::failed("restore", tr("saves.restore_failed_title"), &error, cx)
                    }
                }
                changed(cx);
            },
        );
    }

    fn add_exclusion(&self, folder: bool) {
        let Some(game) = self.game.clone() else {
            return;
        };
        run("saves.settings_failed", move |ctx| {
            let start = local::saves_location(ctx, &game).unwrap_or_default();
            let chosen = if folder {
                pick_folder_in(start)
            } else {
                pick_file_in(start)
            };
            match chosen {
                Some(path) => local::exclude(ctx, &game, &path),
                None => Ok(()),
            }
        });
    }
    fn add_folder(&self) {
        let Some(game) = self.game.clone() else {
            return;
        };
        run("saves.folder_add_failed", move |ctx| match pick_folder() {
            Some(folder) => {
                hydra_cloud_save::actions::add_custom_path(ctx, &game, &folder.to_string_lossy())
                    .map(|_| ())
            }
            None => Ok(()),
        });
    }

    fn snapshot(
        &self,
        entry: &Entry,
        running: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let snapshot = &entry.snapshot;
        let id = |what: &str| SharedString::from(format!("save-{what}-{}", snapshot.id));
        let busy = self.restoring.is_some();
        let details = format!(
            "{} · {} · {}",
            kind(entry),
            snapshot.device_name,
            super::size(snapshot.size())
        );
        let mut title = super::when(&snapshot.created_at).to_string();
        if !entry.note.text.is_empty() {
            title = format!("{title} · \u{201c}{}\u{201d}", entry.note.text);
        }
        let period = self
            .loaded
            .as_ref()
            .and_then(|l| l.periods.get(&snapshot.id))
            .map(|p| {
                div()
                    .flex_none()
                    .px(px(8.))
                    .rounded_full()
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(theme::TINY_SIZE))
                    .text_color(hex(theme::BODY))
                    .child(keep::period_name(*p))
            });
        if let Some(selected) = &self.selected {
            let on = selected.contains(&snapshot.id);
            let (ids, group) = ([snapshot.id.clone()], id("tick"));
            return card()
                .id(group.clone())
                .group(group.clone())
                .flex_row()
                .items_center()
                .when(on, |d| {
                    d.bg(theme::with_alpha(hex(0xffffff), 0.08))
                        .border_color(theme::with_alpha(hex(0xffffff), 0.35))
                })
                .cursor_pointer()
                .map(crate::components::focus::keyboard_button)
                .on_click(cx.listener(move |s: &mut Self, _, _, cx| s.tick(&ids, !on, cx)))
                .child(check_box(on, false, group))
                .child(
                    column(2.)
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .child(heading(title.into()))
                                .when(entry.note.keep, |d| {
                                    d.child(
                                        gpui::svg()
                                            .path(crate::assets::icon("pin"))
                                            .size(px(14.))
                                            .flex_none()
                                            .text_color(hex(theme::BODY)),
                                    )
                                })
                                .children(period),
                        )
                        .child(small(details)),
                )
                .into_any_element();
        }
        let action = |what: &str, theme: ButtonTheme| button(id(what), theme).small(true);
        let icon_only = |what: &str, button: gpui::Stateful<gpui::Div>, label: SharedString| {
            crate::components::tooltip::attach(
                button,
                id(what),
                label,
                crate::components::tooltip::Place::Top,
            )
        };
        let (note, keep, delete, restore) =
            (entry.clone(), entry.clone(), entry.clone(), entry.clone());
        let note_label = if entry.note.text.is_empty() {
            tr("saves.add_note")
        } else {
            tr("saves.edit_note")
        };
        let mut actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .child(icon_only(
                "note",
                action("note", ButtonTheme::Outline)
                    .glyph("note-pen", 16.)
                    .on_click(cx.listener(move |s: &mut Self, _, _, cx| s.edit_note(&note, cx))),
                note_label,
            ));
        // only automatic ones are ever deleted by themselves
        if snapshot.kind == Kind::Automatic {
            let (theme, label) = if entry.note.keep {
                (ButtonTheme::Primary, tr("saves.unpin"))
            } else {
                (ButtonTheme::Outline, tr("saves.pin"))
            };
            actions = actions.child(icon_only(
                "keep",
                action("keep", theme)
                    .glyph("pin", 16.)
                    .on_click(cx.listener(move |s: &mut Self, _, _, _| {
                        s.set_note(
                            keep.snapshot.id.clone(),
                            Note {
                                text: keep.note.text.clone(),
                                keep: !keep.note.keep,
                            },
                        )
                    })),
                label,
            ));
        }
        actions = actions
            .child(
                action("delete", ButtonTheme::Outline)
                    .glyph("trash-14", 14.)
                    .label(tr("saves.delete"))
                    .disabled(busy)
                    .on_click(cx.listener(move |s: &mut Self, _, _, cx| s.ask_delete(&delete, cx))),
            )
            .child(if self.restoring.as_ref() == Some(&snapshot.id) {
                spinner(16., hex(theme::MUTED), window)
            } else {
                action("restore", ButtonTheme::Outline)
                    .glyph("history", 14.)
                    .label(tr("saves.restore"))
                    .disabled(busy || running || !entry.complete)
                    .on_click(
                        cx.listener(move |s: &mut Self, _, _, cx| s.ask_restore(&restore, cx)),
                    )
                    .into_any_element()
            });
        let open = self.open_files.contains(&snapshot.id);
        let toggle = snapshot.id.clone();
        card()
            .flex_row()
            .flex_wrap()
            .items_center()
            // the text opens and closes the snapshot's files
            .child(
                column(2.)
                    .id(id("files"))
                    .map(crate::components::focus::keyboard_button)
                    .cursor_pointer()
                    .on_click(cx.listener(move |s: &mut Self, _, _, cx| {
                        if !s.open_files.remove(&toggle) {
                            s.open_files.insert(toggle.clone());
                        }
                        cx.notify();
                    }))
                    .flex_1()
                    .min_w(px(220.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                gpui::svg()
                                    .path(crate::assets::icon(if open {
                                        "chevron-down"
                                    } else {
                                        "chevron-right-12"
                                    }))
                                    .size(px(12.))
                                    .flex_none()
                                    .text_color(hex(theme::BODY)),
                            )
                            .child(heading(title.into()))
                            .children(period),
                    )
                    .child(small(details))
                    .when(!entry.complete, |d| {
                        d.child(small(tr("saves.incomplete")).text_color(hex(theme::WARNING)))
                    }),
            )
            .child(actions)
            .when(open, |d| d.child(file_tree(id("tree"), entry)))
            .into_any_element()
    }

    /// A list the user adds to and removes from.
    #[allow(clippy::too_many_arguments)]
    fn editable(
        &self,
        what: &'static str,
        title: SharedString,
        text: SharedString,
        items: Vec<SharedString>,
        adds: Vec<(SharedString, fn(&mut Self, &mut Context<Self>))>,
        on_remove: fn(&mut Self, usize),
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        column(8.)
            .child(column(2.).child(heading(title)).child(small(text)))
            .children(items.into_iter().enumerate().map(|(i, item)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(path_box(item.to_string()))
                    .child(
                        button(
                            SharedString::from(format!("saves-{what}-remove-{i}")),
                            ButtonTheme::Outline,
                        )
                        .label(tr("saves.remove"))
                        .on_click(cx.listener(move |s: &mut Self, _, _, _| on_remove(s, i))),
                    )
            }))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .children(adds.into_iter().enumerate().map(|(i, (label, on_add))| {
                        button(
                            SharedString::from(format!("saves-{what}-add-{i}")),
                            ButtonTheme::Outline,
                        )
                        .label(label)
                        .on_click(cx.listener(move |s: &mut Self, _, _, cx| on_add(s, cx)))
                    })),
            )
    }
    fn options(
        &self,
        settings: &Settings,
        game: &GameId,
        folders: &[(String, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let own = settings.game(game);
        self.keep
            .update(cx, |k, cx| k.set(settings, Some(game), cx));
        let mut options = vec![
            SelectOption::new("", timer_label(settings.timer)).note(tr("saves.global_default")),
        ];
        options.extend(timers(own.timer));
        let value = own.timer.map(|n| n.to_string()).unwrap_or_default();
        let timer = self.timer.render_with(
            "saves-game-timer",
            &options,
            &value,
            false,
            FIT,
            window,
            cx,
            |s: &mut Self| &mut s.timer,
            |s: &mut Self, value, _, cx| {
                if value != CUSTOM {
                    let timer = value.parse().ok();
                    s.update(move |g| g.timer = timer);
                    return;
                }
                let current = s
                    .loaded
                    .as_ref()
                    .and_then(|l| l.settings.as_ref())
                    .zip(s.game.as_ref())
                    .map_or(0, |(settings, game)| {
                        settings.game(game).timer.unwrap_or(settings.timer)
                    });
                let weak = cx.entity().downgrade();
                ask_minutes(
                    current,
                    move |timer, cx| {
                        let _ = weak.update(cx, |s, _| s.update(move |g| g.timer = Some(timer)));
                    },
                    cx,
                );
            },
        );
        let (off, files) = (own.off, settings.settings_files_of(game));
        column(20.)
            .child(
                checkbox("saves-automatic", !off, tr("saves.automatic"), false).on_click(
                    cx.listener(move |s: &mut Self, _, _, _| s.update(move |g| g.off = !off)),
                ),
            )
            // no timer without automatic snapshots
            .when(!off, |d| {
                d.child(
                    column(8.)
                        .child(heading(tr("saves.timer")))
                        .child(div().flex().child(timer))
                        .child(small(tr("saves.timer_text"))),
                )
            })
            .child(
                column(8.)
                    .child(heading(tr("saves.limit")))
                    .child(self.keep.clone()),
            )
            .child(
                column(4.)
                    .child(
                        checkbox(
                            "saves-settings-files",
                            files,
                            tr("saves.settings_files"),
                            false,
                        )
                        .on_click(cx.listener(
                            move |s: &mut Self, _, _, _| {
                                s.update(move |g| g.settings_files = Some(!files))
                            },
                        )),
                    )
                    .child(small(tr("saves.settings_files_text"))),
            )
            .child(small(tr("saves.hotkey")))
            .child(self.editable(
                "exclusion",
                tr("saves.exclusions"),
                tr("saves.exclusions_text"),
                own.exclude.iter().map(|e| e.clone().into()).collect(),
                vec![
                    (tr("saves.exclude_folder"), |s, _| s.add_exclusion(true)),
                    (tr("saves.exclude_file"), |s, _| s.add_exclusion(false)),
                ],
                |s, i| {
                    s.update(move |g| {
                        if i < g.exclude.len() {
                            g.exclude.remove(i);
                        }
                    })
                },
                cx,
            ))
            .child(
                self.editable(
                    "folder",
                    tr("saves.folders"),
                    tr("saves.folders_text"),
                    folders
                        .iter()
                        .map(|(_, path)| path.clone().into())
                        .collect(),
                    vec![(tr("saves.folder_add"), |s, _| s.add_folder())],
                    |s, i| {
                        let raw = s
                            .loaded
                            .as_ref()
                            .and_then(|l| l.folders.get(i))
                            .map(|(raw, _)| raw.clone());
                        if let (Some(game), Some(raw)) = (s.game.clone(), raw) {
                            run("saves.folder_remove_failed", move |ctx| {
                                local::remove_save_folder(ctx, &game, &raw)
                            });
                        }
                    },
                    cx,
                ),
            )
    }
}

impl GameSaves {
    /// (snapshots, bytes on disk, the newest one's time) of `id`, once read.
    pub(super) fn summary(&self, id: &GameId) -> Option<(usize, u64, Option<SharedString>)> {
        let loaded = self
            .loaded
            .as_ref()
            .filter(|_| self.game.as_ref() == Some(id))?;
        let latest = loaded
            .entries
            .first()
            .map(|e| super::when(&e.snapshot.created_at));
        Some((loaded.entries.len(), loaded.disk_size, latest))
    }

    /// The Saves page under the hero: the snapshots, or how to get the first.
    fn list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let (Some(game), Some(loaded)) = (self.game.clone(), self.loaded.as_ref()) else {
            return column(16.).child(spinner(22., hex(theme::MUTED), window));
        };
        let text = |text: SharedString| div().text_color(hex(theme::BODY)).child(text);
        let error = loaded
            .error
            .as_ref()
            .map(|e| text(super::message(e)).text_color(hex(theme::ERROR)));
        if !loaded.settings.as_ref().is_some_and(|s| s.folder.is_some()) {
            return column(16.)
                .items_center()
                .py(px(32.))
                .child(text(tr("saves.no_folder")))
                .child(
                    button("saves-page-choose", ButtonTheme::Primary)
                        .label(tr("saves.choose_folder"))
                        .on_click(|_, _, cx| questions::ask_folder(cx)),
                );
        }
        if loaded.entries.is_empty() {
            return column(12.)
                .items_center()
                .py(px(32.))
                .children(error)
                .child(
                    gpui::svg()
                        .path(crate::assets::icon("history"))
                        .size(px(40.))
                        .text_color(theme::with_alpha(hex(theme::BODY), 0.6)),
                )
                .child(heading(tr("saves.empty_title")).text_size(px(18.)))
                .child(small(tr("saves.empty_text")).max_w(px(420.)).text_center())
                .child(
                    button("saves-create", ButtonTheme::Primary)
                        .label(tr("saves.create_snapshot"))
                        .on_click(move |_, _, _| super::take_now(game.clone())),
                );
        }
        let large = loaded
            .entries
            .first()
            .filter(|e| e.snapshot.size() > local::LARGE_BYTES)
            .map(|e| {
                small(tr_with(
                    "saves.large_text",
                    &[("size", super::size(e.snapshot.size()).into())],
                ))
                .text_color(hex(theme::WARNING))
            });
        let running = crate::services::games::is_running(&game.level_key(), cx);
        column(8.)
            .children(error)
            .children(large)
            .when(running, |d| d.child(small(tr("saves.close_to_restore"))))
            .child(self.sections(running, window, cx))
    }
}

impl Render for GameSaves {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.view {
            View::Options => {}
            View::Page => return self.list(window, cx),
            View::Settings => {
                let (Some(game), Some(loaded)) = (self.game.clone(), self.loaded.as_ref()) else {
                    return column(16.).child(spinner(22., hex(theme::MUTED), window));
                };
                let folders = loaded.folders.clone();
                return match loaded.settings.clone().filter(|s| s.folder.is_some()) {
                    Some(settings) => self.options(&settings, &game, &folders, window, cx),
                    None => column(16.)
                        .child(
                            div()
                                .text_color(hex(theme::BODY))
                                .child(tr("saves.no_folder")),
                        )
                        .child(
                            div().flex().child(
                                button("saves-window-choose", ButtonTheme::Primary)
                                    .label(tr("saves.choose_folder"))
                                    .on_click(|_, _, cx| questions::ask_folder(cx)),
                            ),
                        ),
                };
            }
        }
        let title = div()
            .h(px(28.))
            .flex()
            .items_center()
            .text_size(px(21.))
            .font_weight(FontWeight::BOLD)
            .text_color(hex(theme::BODY))
            .child(tr("saves.title"));
        let (Some(game), Some(loaded)) = (self.game.as_ref(), self.loaded.as_ref()) else {
            return column(16.)
                .child(title)
                .child(spinner(22., hex(theme::MUTED), window));
        };
        let text = |text: SharedString| div().text_color(hex(theme::BODY)).child(text);
        let Some(settings) = loaded.settings.as_ref().filter(|s| s.folder.is_some()) else {
            return column(16.)
                .child(title)
                .child(text(tr("saves.no_folder")))
                .child(
                    div().flex().child(
                        button("saves-choose", ButtonTheme::Primary)
                            .label(tr("saves.choose_folder"))
                            .on_click(|_, _, cx| questions::ask_folder(cx)),
                    ),
                );
        };
        let running = crate::services::games::is_running(&game.level_key(), cx);
        let count = if loaded.entries.is_empty() {
            tr("saves.none")
        } else {
            tr_count(
                "saves.count",
                loaded.entries.len() as f64,
                &[("size", super::size(loaded.disk_size).into())],
            )
        };
        let large = loaded
            .entries
            .first()
            .filter(|e| e.snapshot.size() > local::LARGE_BYTES)
            .map(|e| {
                small(tr_with(
                    "saves.large_text",
                    &[("size", super::size(e.snapshot.size()).into())],
                ))
                .text_color(hex(theme::WARNING))
            });
        let take = game.clone();
        column(20.)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.))
                    .child(column(4.).child(title).child(text(count)))
                    .child(
                        button("saves-take", ButtonTheme::Primary)
                            .glyph("bp-floppy-disk", 16.)
                            .label(tr("saves.take"))
                            .on_click(move |_, _, _| super::take_now(take.clone())),
                    ),
            )
            .children(
                loaded
                    .error
                    .as_ref()
                    .map(|e| text(super::message(e)).text_color(hex(theme::ERROR))),
            )
            .children(large)
            .when(running && !loaded.entries.is_empty(), |d| {
                d.child(small(tr("saves.close_to_restore")))
            })
            .children(self.selection_bar(cx).map(|bar| div().flex().child(bar)))
            .child(self.sections(running, window, cx))
            .child(self.options(settings, game, &loaded.folders, window, cx))
    }
}

impl GeneralSaves {
    fn read(&mut self) {
        if let Some(ctx) = hydra_cloud_save::ctx::try_ctx() {
            self.settings = local::settings(&ctx);
        }
    }
}

pub(super) fn update_game(game: GameId, change: impl FnOnce(&mut GameSettings) + Send + 'static) {
    run("saves.settings_failed", move |ctx| {
        local::update_game(ctx, &game, change)
    });
}

pub(super) fn update_general(change: impl FnOnce(&mut Settings) + Send + 'static) {
    run("saves.settings_failed", move |ctx| {
        local::update_settings(ctx, change).map(|_| ())
    });
}

impl Render for GeneralSaves {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let folder = self.settings.folder.clone();
        let has_folder = folder.is_some();
        let shown = folder
            .as_ref()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_else(|| tr("saves.folder_none").to_string());
        let row = div()
            .flex()
            .gap(px(8.))
            .child(path_box(shown))
            .children(folder.map(|folder| {
                button("saves-open-folder", ButtonTheme::Outline)
                    .label(tr("saves.show"))
                    .on_click(move |_, _, cx| cx.open_with_system(&folder))
            }))
            .child(
                button("saves-change-folder", ButtonTheme::Outline)
                    .label(if has_folder {
                        tr("saves.change")
                    } else {
                        tr("saves.choose_folder")
                    })
                    .on_click(|_, _, cx| questions::ask_folder(cx)),
            );
        let settings = &self.settings;
        self.keep.update(cx, |k, cx| k.set(settings, None, cx));
        let timer = self.timer.render_with(
            "saves-timer",
            &timers(Some(self.settings.timer)),
            &self.settings.timer.to_string(),
            false,
            FIT,
            window,
            cx,
            |s: &mut Self| &mut s.timer,
            |s: &mut Self, value, _, cx| {
                if value == CUSTOM {
                    ask_minutes(
                        s.settings.timer,
                        |timer, _| update_general(move |s| s.timer = timer),
                        cx,
                    );
                } else if let Ok(timer) = value.parse() {
                    update_general(move |s| s.timer = timer);
                }
            },
        );
        let files = self.settings.settings_files;
        let label = |text: SharedString| div().text_color(hex(theme::BODY)).child(text);
        column(16.)
            .child(
                group(tr("saves.folder"))
                    .child(column(8.).child(row).child(small(tr("saves.folder_text")))),
            )
            .when(has_folder, |d| {
                d.child(
                    group(tr("saves.group_snapshots"))
                        .child(
                            column(8.)
                                .child(label(tr("saves.timer")))
                                .child(div().flex().child(timer))
                                .child(small(tr("saves.timer_text"))),
                        )
                        .child(
                            column(8.)
                                .child(label(tr("saves.limit")))
                                .child(self.keep.clone()),
                        )
                        .child(
                            column(4.)
                                .child(
                                    checkbox(
                                        "saves-general-settings-files",
                                        files,
                                        tr("saves.settings_files"),
                                        false,
                                    )
                                    .on_click(
                                        move |_, _, _| {
                                            update_general(move |s| s.settings_files = !files)
                                        },
                                    ),
                                )
                                .child(small(tr("saves.settings_files_text"))),
                        ),
                )
                .child(group(tr("saves.group_shortcut")).child(small(tr("saves.hotkey"))))
            })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_snapshots_files_are_a_tree_under_their_locations() {
        let files = [
            ("<docs>", "Game/slot2.sav", 2),
            ("<app>", "settings.ini", 3),
            ("<docs>", "Game/slot1.sav", 1),
        ];
        let rows: Vec<_> = super::tree(files.into_iter())
            .into_iter()
            .map(|r| (r.depth, r.name, r.size))
            .collect();
        let row = |depth, name: &str, size| (depth, name.to_string(), size);
        assert_eq!(
            rows,
            [
                row(0, "<app>", None),
                row(1, "settings.ini", Some(3)),
                row(0, "<docs>", None),
                row(1, "Game", None),
                row(2, "slot1.sav", Some(1)),
                row(2, "slot2.sav", Some(2)),
            ]
        );
    }

    #[test]
    fn sections_follow_the_calendar() {
        use super::Section::*;
        let day = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).unwrap();
        for (taken, today, section) in [
            (day(2026, 12, 29), day(2026, 12, 29), Today),
            (day(2026, 12, 30), day(2026, 12, 29), Today),
            (day(2026, 12, 28), day(2026, 12, 29), Week),
            (day(2025, 12, 30), day(2026, 1, 2), Week),
            (day(2026, 12, 22), day(2026, 12, 29), ThisYear),
            (day(2025, 12, 20), day(2026, 1, 2), Year(2025)),
        ] {
            assert_eq!(super::section(taken, today), section, "{taken} on {today}");
        }
    }

    #[test]
    fn a_custom_timer_is_whole_minutes_up_to_a_day() {
        assert_eq!(super::minutes(" 45 "), Some(45));
        assert_eq!(super::minutes("1440"), Some(1440));
        for wrong in ["", "0", "1441", "-5", "1.5", "ten"] {
            assert_eq!(super::minutes(wrong), None, "{wrong:?}");
        }
    }
}

use std::collections::HashMap;
use std::path::PathBuf;

use futures::StreamExt;
use gpui::prelude::*;
use gpui::{AnyElement, App, Context, Div, Entity, FontWeight, SharedString, div, px, relative};
use gpui_elements::editable_text::{EditableTextState, TextChanged};
use hydra_launch::wine_manager::library;
use hydra_launch::wine_manager::releases::{Release, Tool};

use crate::app::{tr, tr_count, tr_with};
use crate::components::compact::{self, boxed};
use crate::components::modal::{self, Confirm};
use crate::components::segmented::segmented;
use crate::components::text_field::{FieldTheme, text_field, text_state};
use crate::components::title_tip::title;

use crate::components::{Button, ButtonTheme, button};
use crate::data::{self, format_bytes};
use crate::images::{ImageCache, Recipe};
use crate::services::wine_manager::{self as service, Action, PrefixRow, Snapshot, Version};
use crate::sidebar::game_icon;
use crate::theme::{self, hex, white, with_alpha};
use crate::ui_thread;

const BLUE: u32 = 0x7fb2f0;
const AMBER: u32 = 0xe8b56a;
const GREY: u32 = 0x8a8f9c;
const THUMBS: usize = 3;
const NAMED: usize = 8;
const TOOLS_WIDTH: f32 = 160.;
const ACTION_WIDTH: f32 = 104.;
#[cfg(test)]
const NAME_WIDTH: f32 = 160.;
const NARROW: f32 = 640.;
const LABELLED_GAMES: f32 = 778.;
const OUTSIDE: f32 = 578.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Dashboard,
    Browse,
    Games,
}

impl Tab {
    const ALL: [(Tab, &'static str, &'static str); 3] = [
        (Tab::Dashboard, "dashboard", "apps"),
        (Tab::Browse, "browse", "globe"),
        (Tab::Games, "games", "gamepad-2"),
    ];
}

pub struct WineManager {
    width: Option<f32>,
    tab: Tab,
    tool: Tool,
    search: Entity<EditableTextState>,
    icons: ImageCache,
    games: HashMap<String, (Option<String>, u8)>,
    _search: gpui::Subscription,
}

struct PageGlobal(Entity<WineManager>);

impl gpui::Global for PageGlobal {}

pub fn entity(cx: &mut App) -> Entity<WineManager> {
    if let Some(page) = cx.try_global::<PageGlobal>() {
        return page.0.clone();
    }
    let page = cx.new(|cx| {
        let search = text_state(cx);
        let _search = cx.subscribe(&search, |_, _, _: &TextChanged, cx| cx.notify());
        let (done_tx, mut done_rx) = futures::channel::mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            while let Some(done) = done_rx.next().await {
                let finished = this.update(cx, |page: &mut WineManager, cx| {
                    if page.icons.finish(done) {
                        cx.notify();
                    }
                });
                if finished.is_err() {
                    break;
                }
            }
        })
        .detach();
        WineManager {
            width: None,
            icons: ImageCache::new(crate::app::loader(), done_tx).with_failed_retry(),
            games: HashMap::new(),
            tab: Tab::Dashboard,
            tool: Tool::GeProton,
            search,
            _search,
        }
    });
    cx.set_global(PageGlobal(page.clone()));
    page
}

pub fn opened(cx: &mut App) {
    service::refresh();
    service::browse(entity(cx).read(cx).tool);
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Columns {
    folded: bool,
    icons: bool,
    text: f32,
    size: f32,
    actions: f32,
    lead: f32,
}

impl Columns {
    fn installed(width: f32) -> Columns {
        let folded = width < NARROW;
        Columns {
            folded,
            icons: folded,
            text: if folded { 0. } else { 110. },
            size: if folded { 0. } else { 70. },
            actions: if folded { 163. } else { 190. },
            lead: 0.,
        }
    }

    fn games(width: f32) -> Columns {
        let folded = width < NARROW;
        let icons = width < LABELLED_GAMES;
        Columns {
            folded,
            icons,
            text: if folded { 0. } else { 150. },
            size: if folded { 0. } else { 70. },
            actions: if icons { 96. } else { 280. },
            lead: 20.,
        }
    }

    fn cells(&self, text: impl IntoElement, size: impl IntoElement) -> Vec<Div> {
        if self.folded {
            return Vec::new();
        }
        vec![cell(self.text).child(text), cell(self.size).child(size)]
    }

    fn actions(&self) -> Div {
        let row = actions();
        if self.folded {
            row
        } else {
            row.w(px(self.actions))
        }
    }

    #[cfg(test)]
    fn taken(&self) -> f32 {
        let cells: Vec<f32> = [self.text, self.size, self.actions, self.lead]
            .into_iter()
            .filter(|width| *width > 0.)
            .collect();
        cells.iter().sum::<f32>() + 12. * cells.len() as f32 + 30.
    }
}

fn size(bytes: u64) -> SharedString {
    format_bytes(bytes as f64).into()
}

fn muted() -> gpui::Rgba {
    with_alpha(hex(theme::BODY), 0.7)
}

fn cell(width: f32) -> Div {
    div()
        .w(px(width))
        .flex_none()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_color(muted())
}

fn row() -> Div {
    div()
        .min_h(px(52.))
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(12.))
        .border_t_1()
        .border_color(theme::border())
}

fn head(cells: Vec<Div>) -> Div {
    div()
        .px(px(14.))
        .py(px(8.))
        .flex()
        .items_center()
        .gap(px(12.))
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .children(cells)
}

fn grow() -> Div {
    div().flex_1().min_w_0()
}

fn small_button(id: impl Into<gpui::ElementId>, glyph: &str, key: &str, icon_only: bool) -> Button {
    let shown = button(id, ButtonTheme::Outline)
        .small(true)
        .glyph(glyph, 14.);
    if icon_only {
        shown.w(px(28.)).px_0()
    } else {
        shown.label(tr(key))
    }
}

fn tip(shown: gpui::Stateful<Div>, key: &str, icon_only: bool) -> gpui::Stateful<Div> {
    if icon_only {
        title(shown, tr(key))
    } else {
        shown
    }
}

fn joined(parts: impl IntoIterator<Item = SharedString>) -> Option<SharedString> {
    let parts: Vec<String> = parts
        .into_iter()
        .filter(|part| !part.is_empty() && part.as_ref() != "—")
        .map(|part| part.to_string())
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · ").into())
}

fn actions() -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(6.))
}

fn two_lines(first: SharedString, second: Option<SharedString>) -> Div {
    grow()
        .child(compact::name(first))
        .children(second.map(|second| compact::note(second).text_size(px(11.))))
}

fn message(text: SharedString) -> Div {
    row().text_color(muted()).child(text)
}

fn library_icons() -> HashMap<String, (Option<String>, u8)> {
    let badges = data::SidebarBadges::of(&serde_json::Map::new());
    crate::app::library()
        .iter()
        .flat_map(|group| {
            let row = data::sidebar_row(group, badges);
            let found = (row.icon_url, row.fallback);
            group.members.iter().chain([&group.game]).map(move |game| {
                let key = format!("{}:{}", game.shop(), game.object_id());
                (key, found.clone())
            })
        })
        .collect()
}

fn progress(done: u64, total: Option<u64>, width: f32) -> (Div, SharedString) {
    let fraction = total
        .filter(|total| *total > 0)
        .map(|total| (done as f32 / total as f32).min(1.));
    let bar = div()
        .w(px(width))
        .h(px(6.))
        .rounded(px(3.))
        .bg(white(0.12))
        .child(
            div()
                .h(px(6.))
                .w(relative(fraction.unwrap_or(0.)))
                .rounded(px(3.))
                .bg(hex(BLUE)),
        );
    let label = match fraction {
        Some(fraction) => format!("{}%", (fraction * 100.) as u32).into(),
        None => size(done),
    };
    (bar, label)
}

fn downloading(id: String, release: &Release, width: f32) -> Option<[AnyElement; 2]> {
    let download = service::download_of(release)?;
    let (bar, label) = progress(download.done(), release.size, width);
    let release = release.clone();
    let stop = button(SharedString::from(id), ButtonTheme::Outline)
        .small(true)
        .glyph("x", 14.)
        .label(label)
        .on_click(move |_, _, _| service::cancel(&release));
    Some([
        bar.into_any_element(),
        title(stop, tr("cancel")).into_any_element(),
    ])
}

fn names(titles: &[String]) -> String {
    let mut text = titles[..titles.len().min(NAMED)].join(", ");
    if titles.len() > NAMED {
        text.push_str(&format!(", +{}", titles.len() - NAMED));
    }
    text
}

fn remove_version(snapshot: &Snapshot, version: &Version, cx: &mut App) {
    let path = version.installed.path.clone();
    if version.used_titles.is_empty() && !version.is_default {
        service::remove(vec![path], cx);
        return;
    }
    let next = library::fallback(&path, snapshot.default_proton.as_deref())
        .and_then(|next| next.file_name())
        .map(|name| SharedString::from(name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| tr("wine_manager.umu_default"));
    let used = (!version.used_titles.is_empty()).then(|| {
        tr_with(
            "wine_manager.remove_used_by",
            &[("games", names(&version.used_titles).as_str().into())],
        )
    });
    let default = version
        .is_default
        .then(|| tr("wine_manager.remove_default"));
    let text: Vec<_> = default.into_iter().chain(used).collect();
    let mut confirm = Confirm::new(
        tr_with(
            "wine_manager.remove_title",
            &[("name", version.installed.name.as_str().into())],
        ),
        SharedString::from(text.join("\n")),
        tr("wine_manager.remove"),
        tr("cancel"),
        true,
        move |_, cx| service::remove(vec![path], cx),
    );
    confirm.note = Some(tr_with(
        "wine_manager.remove_fallback",
        &[("name", next.as_ref().into())],
    ));
    modal::confirm(confirm, cx);
}

fn confirm_delete_backup(path: PathBuf, archive: PathBuf, games: SharedString, cx: &mut App) {
    modal::confirm(
        Confirm::new(
            tr_with(
                "wine_manager.delete_backup_title",
                &[("games", games.as_ref().into())],
            ),
            tr("wine_manager.delete_backup_text"),
            tr("wine_manager.delete_backup"),
            tr("cancel"),
            true,
            move |_, _| service::delete_backup(path, archive),
        ),
        cx,
    );
}

fn confirm_action(row: PrefixRow, games: SharedString, action: Action) {
    let (heading, label, note) = match action {
        Action::Delete => (
            "wine_manager.delete_title",
            "wine_manager.delete",
            "wine_manager.delete_note",
        ),
        _ => (
            "wine_manager.recreate_title",
            "wine_manager.recreate",
            "wine_manager.removed_note",
        ),
    };
    service::summary(row.prefix.clone(), move |found, cx| {
        let (summary, saves) = match found {
            Ok(found) => found,
            Err(error) => {
                crate::services::hydra_toast::error(error, cx);
                return;
            }
        };
        let text = tr_with(
            "wine_manager.backup_list",
            &[
                ("saves", size(saves).as_ref().into()),
                ("files", size(summary.bytes - saves).as_ref().into()),
                (
                    "registry",
                    summary.registry_values.to_string().as_str().into(),
                ),
            ],
        );
        let mut confirm = Confirm::new(
            tr_with(heading, &[("games", games.as_ref().into())]),
            text,
            tr(label),
            tr("cancel"),
            matches!(action, Action::Delete),
            move |_, _| service::act(row.prefix, action),
        );
        confirm.note = Some(tr(note));
        modal::confirm(confirm, cx);
    });
}

fn pick_new_folder(row: PrefixRow) {
    let current = row.prefix.path.clone();
    let start = current.clone();
    ui_thread::spawn(
        "wine-manager-move",
        move || {
            if let Some(path) = std::env::var_os("HYDRA_DEV_PICK_FOLDERS") {
                return Some(PathBuf::from(path));
            }
            let mut dialog = crate::services::file_dialog::FileDialog::new();
            if let Some(parent) = start.parent() {
                dialog = dialog.set_directory(parent);
            }
            dialog.pick_folder()
        },
        move |picked: Option<PathBuf>, _| {
            let Some(picked) = picked else { return };
            let used = std::fs::read_dir(&picked).is_ok_and(|mut entries| entries.next().is_some());
            let to = match current.file_name() {
                Some(name) if used => picked.join(name),
                _ => picked,
            };
            service::act(row.prefix, Action::Move(to));
        },
    );
}

impl WineManager {
    fn content_width(&self) -> f32 {
        self.width.unwrap_or(NARROW)
    }

    fn measure(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let page = cx.entity().downgrade();
        let shown = self.width;
        gpui::canvas(
            move |bounds, _, cx| {
                let width = f32::from(bounds.size.width);
                if shown == Some(width) {
                    return;
                }
                cx.defer(move |cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.width = Some(width);
                        cx.notify();
                    });
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
    }

    fn load_icons(&mut self, window: &mut gpui::Window) {
        self.games = library_icons();
        let px = (20.0 * window.scale_factor()).ceil() as u32;
        self.icons.drop_evicted(window);
        self.icons.set_wanted(
            self.games
                .values()
                .filter_map(|(url, _)| url.clone())
                .collect(),
        );
        for url in self.games.values().filter_map(|(url, _)| url.as_ref()) {
            self.icons.request(url, Recipe::SquareContain { px }, px);
        }
    }

    fn thumbs(&self, keys: &[String]) -> Div {
        div()
            .flex()
            .gap(px(4.))
            .children(keys.iter().take(THUMBS).map(|key| {
                let (url, fallback) = self.games.get(key).cloned().unwrap_or_default();
                let art = url
                    .and_then(|url| self.icons.get(&url))
                    .map(|art| art.image.clone());
                game_icon(art, fallback, |image| image)
            }))
    }

    fn set_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        self.tool = tool;
        service::browse(tool);
        cx.notify();
    }

    fn toolbar(&mut self, cx: &mut Context<Self>) -> Div {
        let tabs = Tab::ALL
            .into_iter()
            .map(|(_, key, glyph)| {
                let label = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(compact::glyph(glyph))
                    .child(tr(&format!("wine_manager.{key}")));
                (SharedString::from(key), label.into_any_element())
            })
            .collect();
        let current = Tab::ALL
            .into_iter()
            .find(|(tab, _, _)| *tab == self.tab)
            .map_or("dashboard", |(_, key, _)| key);
        let tabs = segmented(
            "wine-manager-tabs",
            tabs,
            current,
            |page: &mut Self, picked, cx| {
                if let Some((tab, _, _)) = Tab::ALL.into_iter().find(|(_, key, _)| *key == picked) {
                    page.tab = tab;
                    cx.notify();
                }
            },
            cx,
        );
        let side = match self.tab {
            Tab::Dashboard => self.remove_unused_button(),
            Tab::Games => Some(
                div()
                    .w(px(220.))
                    .text_size(px(theme::SMALL_SIZE))
                    .font_weight(FontWeight::NORMAL)
                    .child(text_field(
                        "wine-manager-search",
                        &self.search,
                        tr("wine_manager.search"),
                        FieldTheme::Dark,
                    ))
                    .into_any_element(),
            ),
            Tab::Browse => None,
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(tabs)
            .children(side)
    }

    fn remove_unused_button(&self) -> Option<AnyElement> {
        let unused: u64 = service::snapshot()?
            .versions
            .iter()
            .filter(|version| {
                version.unused && !version.installed.tool.is_some_and(Tool::steam_only)
            })
            .map(|version| version.size)
            .sum();
        if unused == 0 {
            return None;
        }
        let label = tr_with(
            "wine_manager.remove_unused",
            &[("size", size(unused).as_ref().into())],
        );
        Some(
            button("wine-manager-remove-unused", ButtonTheme::Outline)
                .small(true)
                .glyph("trash-14", 14.)
                .label(label)
                .on_click(|_, _, cx| service::remove_unused(cx))
                .into_any_element(),
        )
    }

    fn disk_bar(&self, snapshot: &Snapshot) -> Div {
        let versions: u64 = snapshot
            .versions
            .iter()
            .filter(|version| version.installed.removable)
            .map(|version| version.size)
            .sum();
        let prefixes: u64 = snapshot.prefixes.iter().map(|row| row.size).sum();
        let parts = [
            ("versions", versions, BLUE),
            ("prefixes", prefixes, AMBER),
            ("backups", snapshot.backups_bytes, GREY),
        ];
        let total: u64 = parts.iter().map(|(_, bytes, _)| bytes).sum();
        boxed()
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(20.))
                    .gap_y(px(4.))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::BOLD)
                            .child(size(total)),
                    )
                    .children(parts.map(|(key, bytes, color)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().size(px(8.)).rounded(px(2.)).bg(hex(color)))
                            .child(
                                div()
                                    .text_color(muted())
                                    .child(tr(&format!("wine_manager.{key}"))),
                            )
                            .child(size(bytes))
                    })),
            )
            .child(
                div()
                    .h(px(6.))
                    .flex()
                    .gap(px(2.))
                    .overflow_hidden()
                    .rounded(px(3.))
                    .children(parts.iter().filter(|(_, bytes, _)| *bytes > 0).map(
                        |(_, bytes, color)| {
                            div()
                                .h(px(6.))
                                .w(relative(*bytes as f32 / total.max(1) as f32))
                                .bg(hex(*color))
                        },
                    )),
            )
    }

    fn version_row(
        &self,
        snapshot: &Snapshot,
        index: usize,
        version: &Version,
        columns: Columns,
    ) -> Div {
        let installed = &version.installed;
        let in_steam = installed
            .path
            .components()
            .any(|part| part.as_os_str() == "steamapps");
        let note = match &version.update {
            Some(update) => Some(tr_with(
                "wine_manager.available",
                &[("name", update.tag.as_str().into())],
            )),
            None if !installed.removable && in_steam => Some(tr("wine_manager.managed_by_steam")),
            None if !installed.removable => Some(tr("wine_manager.managed_by_system")),
            None if installed.used_by_steam => Some(tr("wine_manager.used_by_steam")),
            None => None,
        };
        let used: AnyElement = if !version.used_by.is_empty() {
            let more = version.used_by.len().saturating_sub(THUMBS);
            let shown = self
                .thumbs(&version.used_by)
                .items_center()
                .when(more > 0, |d| d.child(format!("+{more}")))
                .id(("wine-used", index));
            title(shown, SharedString::from(names(&version.used_titles))).into_any_element()
        } else if installed.removable {
            tr("wine_manager.no_games").into_any_element()
        } else {
            "—".into_any_element()
        };
        let mut buttons = columns.actions();
        let mut stopping = false;
        if let Some(update) = &version.update {
            match downloading(format!("wine-update-stop-{index}"), update, 48.) {
                Some(shown) => {
                    stopping = true;
                    buttons = buttons.children(shown);
                }
                None => {
                    let (update, path) = (update.clone(), installed.path.clone());
                    let shown = small_button(
                        ("wine-update", index),
                        "arrow-up-16",
                        "wine_manager.update",
                        columns.icons,
                    )
                    .on_click(move |_, _, _| service::download(update.clone(), Some(path.clone())));
                    buttons = buttons.child(tip(shown, "wine_manager.update", columns.icons));
                }
            }
        }
        if installed.removable {
            let (snapshot, version) = (snapshot.clone(), version.clone());
            let icon_only = columns.icons || stopping;
            let shown = small_button(
                ("wine-remove", index),
                "trash-14",
                "wine_manager.remove",
                icon_only,
            )
            .disabled(installed.used_by_steam)
            .on_click(move |_, _, cx| remove_version(&snapshot, &version, cx));
            buttons = buttons.child(tip(shown, "wine_manager.remove", icon_only));
        }
        let bytes: SharedString = if installed.removable {
            size(version.size)
        } else {
            "—".into()
        };
        let second = if columns.folded {
            let users = if !version.used_by.is_empty() {
                tr_count(
                    "wine_manager.used_by_games",
                    version.used_by.len() as f64,
                    &[],
                )
            } else if installed.removable {
                tr("wine_manager.no_games")
            } else {
                SharedString::default()
            };
            joined(note.into_iter().chain([bytes.clone(), users]))
        } else {
            note
        };
        row()
            .child(two_lines(installed.name.clone().into(), second))
            .children(columns.cells(used, bytes).into_iter().rev())
            .child(buttons)
    }

    fn dashboard(&self, snapshot: &Snapshot) -> Div {
        let columns = Columns::installed(self.content_width());
        let mut header = vec![grow().child(tr("wine_manager.installed_version"))];
        header.extend(
            columns
                .cells(tr("wine_manager.used_by_column"), tr("wine_manager.size"))
                .into_iter()
                .rev(),
        );
        if !columns.folded {
            header.push(columns.actions());
        }
        let mut table = boxed().flex().flex_col().child(head(header));
        if snapshot.versions.is_empty() {
            table = table.child(message(tr("wine_manager.no_versions")));
        }
        for (index, version) in snapshot.versions.iter().enumerate() {
            table = table.child(self.version_row(snapshot, index, version, columns));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.disk_bar(snapshot))
            .child(table)
    }

    fn chip(&self, tool: Tool, cx: &mut Context<Self>) -> AnyElement {
        button(
            SharedString::from(format!("wine-tool-{}", tool.id())),
            if tool == self.tool {
                ButtonTheme::Primary
            } else {
                ButtonTheme::Outline
            },
        )
        .small(true)
        .w_full()
        .justify_start()
        .label(tool.label())
        .on_click(cx.listener(move |page, _, _, cx| page.set_tool(tool, cx)))
        .into_any_element()
    }

    fn release_row(&self, snapshot: &Snapshot, index: usize, release: &Release) -> Div {
        let installed: Vec<_> = snapshot
            .versions
            .iter()
            .map(|version| version.installed.clone())
            .collect();
        let here = library::installed_release(release, &installed).and_then(|found| {
            snapshot
                .versions
                .iter()
                .find(|version| version.installed.path == found.path)
        });
        let mut buttons = div().flex_none().flex().items_center().gap(px(6.));
        let mut used_note = None;
        let narrow = self.content_width() < NARROW;
        let bar = if narrow { 48. } else { 110. };
        let wide = |shown: Button| {
            if narrow {
                shown
            } else {
                shown.w(px(ACTION_WIDTH))
            }
        };
        if let Some(shown) = downloading(format!("wine-stop-{index}"), release, bar) {
            buttons = buttons.children(shown);
        } else if let Some(version) = here {
            let steam = version.installed.used_by_steam;
            if !version.used_by.is_empty() {
                used_note = Some(tr_count(
                    "wine_manager.used_by_games",
                    version.used_by.len() as f64,
                    &[],
                ));
            } else if steam {
                used_note = Some(tr("wine_manager.used_by_steam"));
            }
            let (snapshot, version) = (snapshot.clone(), version.clone());
            let shown = wide(small_button(
                ("wine-release-remove", index),
                "trash-14",
                "wine_manager.remove",
                narrow,
            ))
            .disabled(steam || !version.installed.removable)
            .on_click(move |_, _, cx| remove_version(&snapshot, &version, cx));
            buttons = buttons.child(tip(shown, "wine_manager.remove", narrow));
        } else {
            let wanted = release.clone();
            let shown = wide(small_button(
                ("wine-download", index),
                "download",
                "wine_manager.download",
                narrow,
            ))
            .on_click(move |_, _, _| service::download(wanted.clone(), None));
            buttons = buttons.child(tip(shown, "wine_manager.download", narrow));
        }
        let bytes = match release.size {
            Some(bytes) if bytes >= 1 << 20 => size(bytes),
            Some(_) => tr("wine_manager.under_1_mb"),
            None => tr("wine_manager.source"),
        };
        let details = joined(
            [Some(release.date.clone().into()), Some(bytes), used_note]
                .into_iter()
                .flatten(),
        );
        row()
            .child(two_lines(release.tag.clone().into(), details))
            .child(buttons)
    }

    fn browse(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let (steam, proton): (Vec<Tool>, Vec<Tool>) =
            Tool::ALL.into_iter().partition(|tool| tool.steam_only());
        let tools = div()
            .w(px(TOOLS_WIDTH))
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(2.))
            .children(proton.into_iter().map(|tool| self.chip(tool, cx)))
            .child(
                div()
                    .pt(px(10.))
                    .pb(px(4.))
                    .px(px(10.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(muted())
                    .child(tr("wine_manager.steam_only")),
            )
            .children(steam.into_iter().map(|tool| self.chip(tool, cx)));
        let mut table = boxed().flex().flex_col();
        let tool = self.tool;
        match service::releases_of(tool) {
            Some(list) if list.is_empty() => {
                table = table.child(message(tr("wine_manager.no_releases")));
            }
            Some(list) => {
                for (index, release) in list.iter().enumerate() {
                    table = table.child(self.release_row(snapshot, index, release));
                }
            }
            None if service::is_loading(tool) => {
                table = table.child(message(tr("wine_manager.loading")));
            }
            None => {
                table = table.child(
                    message(tr("wine_manager.list_failed"))
                        .justify_between()
                        .flex_wrap()
                        .py(px(8.))
                        .child(
                            button("wine-retry", ButtonTheme::Outline)
                                .small(true)
                                .glyph("sync", 14.)
                                .label(tr("wine_manager.retry"))
                                .on_click(move |_, _, _| service::browse(tool)),
                        ),
                );
            }
        }
        let note = match tool {
            Tool::Cachyos => Some("wine_manager.note_cachyos"),
            Tool::Tkg => Some("wine_manager.note_tkg"),
            Tool::Boxtron => Some("wine_manager.note_dosbox"),
            Tool::Roberta => Some("wine_manager.note_scummvm"),
            _ => None,
        };
        div().flex().items_start().gap(px(12.)).child(tools).child(
            grow()
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(table)
                .children(note.map(|key| compact::hint(tr(key)))),
        )
    }

    fn prefix_row(&self, index: usize, found: &PrefixRow, columns: Columns) -> Div {
        let prefix = &found.prefix;
        let games: SharedString = prefix
            .games
            .iter()
            .map(|game| game.title.as_str())
            .collect::<Vec<_>>()
            .join(", ")
            .into();
        let running = service::is_running(prefix);
        let busy = service::is_busy(&prefix.path);
        let path = prefix.path.display().to_string();
        let home = hydra_core::wine::home().display().to_string();
        let shown: SharedString = if running {
            tr("wine_manager.running")
        } else if busy {
            tr("wine_manager.working")
        } else {
            match path.strip_prefix(&home) {
                Some(rest) => format!("~{rest}").into(),
                None => path.clone().into(),
            }
        };
        let proton: SharedString = prefix
            .games
            .iter()
            .find_map(|game| game.proton.as_ref())
            .and_then(|proton| proton.file_name())
            .map(|name| name.to_string_lossy().into_owned().into())
            .unwrap_or_else(|| tr("wine_manager.umu_default"));
        let keys: Vec<String> = prefix.games.iter().map(|game| game.key.clone()).collect();
        let off = running || busy;
        let action = |id: &'static str, glyph: &'static str, key: &'static str| {
            small_button((id, index), glyph, key, columns.icons).disabled(off)
        };
        let shown = if columns.folded && !off {
            joined([proton.clone(), size(found.size)])
        } else {
            Some(shown)
        };
        let recreate_tip: SharedString = if columns.icons {
            format!(
                "{}\n{}",
                tr("wine_manager.recreate"),
                tr("wine_manager.recreate_tip")
            )
            .into()
        } else {
            tr("wine_manager.recreate_tip")
        };
        let (moved, recreated, deleted) = (found.clone(), found.clone(), found.clone());
        let (for_recreate, for_delete) = (games.clone(), games.clone());
        row()
            .child(self.thumbs(&keys[..keys.len().min(1)]))
            .child(
                title(
                    two_lines(games, shown).id(("wine-prefix", index)),
                    SharedString::from(path),
                )
                .into_any_element(),
            )
            .children(columns.cells(proton, size(found.size)))
            .child(
                columns
                    .actions()
                    .child(tip(
                        action("wine-move", "file-directory", "wine_manager.move")
                            .on_click(move |_, _, _| pick_new_folder(moved.clone())),
                        "wine_manager.move",
                        columns.icons,
                    ))
                    .child(title(
                        action("wine-recreate", "sync", "wine_manager.recreate").on_click(
                            move |_, _, _| {
                                confirm_action(
                                    recreated.clone(),
                                    for_recreate.clone(),
                                    Action::Recreate,
                                )
                            },
                        ),
                        recreate_tip,
                    ))
                    .child(tip(
                        action("wine-delete", "trash-14", "wine_manager.delete").on_click(
                            move |_, _, _| {
                                confirm_action(deleted.clone(), for_delete.clone(), Action::Delete)
                            },
                        ),
                        "wine_manager.delete",
                        columns.icons,
                    )),
            )
    }

    fn games(&self, snapshot: &Snapshot, cx: &mut Context<Self>) -> Div {
        let wanted = self.search.read(cx).as_str().trim().to_lowercase();
        let matches = |title: &str| title.to_lowercase().contains(&wanted);
        let columns = Columns::games(self.content_width());
        let mut header = vec![cell(20.), grow().child(tr("wine_manager.game"))];
        header.extend(columns.cells(tr("wine_manager.version"), tr("wine_manager.size")));
        if !columns.folded {
            header.push(columns.actions());
        }
        let mut table = boxed().flex().flex_col().child(head(header));
        let mut shown = 0;
        for (index, found) in snapshot.prefixes.iter().enumerate() {
            if found.prefix.games.iter().any(|game| matches(&game.title)) {
                table = table.child(self.prefix_row(index, found, columns));
                shown += 1;
            }
        }
        for (index, gone) in snapshot.deleted.iter().enumerate() {
            if !gone.titles.iter().any(|title| matches(title)) {
                continue;
            }
            shown += 1;
            let games: SharedString = gone.titles.join(", ").into();
            let (path, archive) = (gone.path.clone(), gone.backup.path.clone());
            let named = games.clone();
            let delete = small_button(
                ("wine-forget", index),
                "trash-14",
                "wine_manager.delete_backup",
                columns.icons,
            )
            .on_click(move |_, _, cx| {
                confirm_delete_backup(path.clone(), archive.clone(), named.clone(), cx)
            });
            table = table.child(
                row()
                    .child(cell(20.))
                    .child(two_lines(games, Some(tr("wine_manager.deleted_note"))))
                    .children(columns.cells("—", size(gone.backup.size)))
                    .child(columns.actions().child(tip(
                        delete,
                        "wine_manager.delete_backup",
                        columns.icons,
                    ))),
            );
        }
        if shown == 0 {
            let nothing = if snapshot.prefixes.is_empty() && snapshot.deleted.is_empty() {
                "wine_manager.no_prefixes"
            } else {
                "library.no_results"
            };
            table = table.child(message(tr(nothing)));
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(table)
            .when(!snapshot.has_save_folder, |d| {
                d.child(compact::hint(tr("wine_manager.no_save_folder")))
            })
    }
}

impl Render for WineManager {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.width.is_none() {
            let width = f32::from(window.viewport_size().width) - OUTSIDE;
            self.width = Some(width.min(super::HYDRA_PLUS_WIDTH));
        }
        let page = div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(12.))
            .text_size(px(13.))
            .text_color(hex(theme::BODY))
            .child(self.measure(cx))
            .child(self.toolbar(cx));
        let Some(snapshot) = service::snapshot() else {
            return page.child(boxed().child(message(tr("wine_manager.loading"))));
        };
        self.load_icons(window);
        let body = match self.tab {
            Tab::Dashboard => self.dashboard(&snapshot),
            Tab::Browse => self.browse(&snapshot, cx),
            Tab::Games => self.games(&snapshot, cx),
        };
        page.child(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn every_window_leaves_room_for_the_names(width in 420f32..4000.) {
            for columns in [Columns::installed(width), Columns::games(width)] {
                prop_assert!(width - columns.taken() >= NAME_WIDTH, "{width}: {columns:?}");
            }
        }
    }

    #[test]
    fn a_narrow_window_folds_the_columns_under_the_name() {
        for columns in [Columns::installed(446.), Columns::games(446.)] {
            assert!(columns.folded && columns.icons, "{columns:?}");
        }
        for columns in [Columns::installed(880.), Columns::games(880.)] {
            assert!(!columns.folded && !columns.icons, "{columns:?}");
        }
        assert!(!Columns::installed(702.).folded && !Columns::games(702.).folded);
    }
}

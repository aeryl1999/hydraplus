//! The sidebar's Saves grid: the Library page over the games that have
//! snapshots, so its toolbar, menus, card sizes and grid are the same code.
//! Only what differs is here: the storage bar, what a card says, where it
//! leads, and "Scan saves".

use std::collections::HashMap;
use std::time::Instant;

use gpui::{Context, FontWeight, ParentElement, SharedString, Styled, div, px, relative};
use hydra_cloud_save::model::GameId;
use hydra_core::library::{Category, Presentation};
use hydra_downloads::manager::DiskUsage;

use super::{LibraryPage, custom_order};
use crate::app::{tr, tr_count, tr_with};
use crate::data::{self, CardInfo, PageFilters, ViewMode};
use crate::nav::{self, NavEvent};
use crate::theme::{self, black, hex, white};

/// The storage bar's height, and the room it takes above the cards.
pub(super) const STORAGE_HEIGHT: f32 = 60.0;
pub(super) const STORAGE_ROOM: f32 = STORAGE_HEIGHT + 8.0;
/// The games with their own color in the bar; the rest share one.
const COLORS: [u32; 5] = [0xf2a33c, 0x4fb8e8, 0xa98bff, 0x7fd08f, 0xf07a8a];
const OTHER_GAMES: u32 = 0xc9ccd6;
const OTHER_FILES: u32 = 0x6b6f7b;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Stat {
    pub count: usize,
    /// When the newest snapshot was made.
    pub latest: String,
    pub size: u64,
}

/// What the save folder holds, by `shop:objectId`.
#[derive(Default)]
pub(crate) struct SaveData {
    pub stats: HashMap<String, Stat>,
    /// The drive the save folder is on.
    pub drive: Option<DiskUsage>,
    /// Untranslated: it comes from a worker.
    pub problem: Option<hydra_cloud_save::Error>,
}

#[derive(Default)]
pub(super) struct SavesMode {
    pub data: SaveData,
    pub loaded: bool,
    pub scanning: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum NextStep {
    ChooseFolder,
    Scan,
    Nothing,
}

/// A game's snapshots, over every copy of it in the library.
fn stat<'a>(data: &'a SaveData, group: &Presentation) -> Option<&'a Stat> {
    custom_order::group_keys(group)
        .iter()
        .find_map(|key| data.stats.get(key))
}

impl SavesMode {
    pub fn keep(&self, group: &Presentation) -> bool {
        stat(&self.data, group).is_some()
    }

    pub fn next_step(&self) -> NextStep {
        match &self.data.problem {
            None => NextStep::Scan,
            Some(problem) if problem.contains("local_saves_no_folder") => NextStep::ChooseFolder,
            Some(_) => NextStep::Nothing,
        }
    }

    /// The Library's badges say nothing about saves.
    pub fn plain(info: &mut CardInfo) {
        info.show_playtime = false;
        info.hidden_from_others = false;
        info.concealed = false;
        info.steam_badge = false;
        info.epic_badge = false;
        info.platform_label = SharedString::default();
        info.ready = false;
        info.show_achievements = false;
        info.size_bars.clear();
    }

    /// The snapshot count, and the title over when and how big.
    pub fn labels(&self, card: gpui::Div, group: &Presentation) -> gpui::Div {
        let Some(stat) = stat(&self.data, group) else {
            return card;
        };
        card.child(
            div()
                .absolute()
                .top(px(8.))
                .right(px(8.))
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(black(0.6))
                .text_size(px(theme::TINY_SIZE))
                .text_color(hex(theme::MUTED))
                .child(tr_count("saves.snapshots", stat.count as f64, &[])),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .p(px(10.))
                .bg(black(0.6))
                .flex()
                .flex_col()
                .child(
                    div()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(theme::SMALL_SIZE))
                        .font_weight(FontWeight::BOLD)
                        .text_color(hex(0xffffff))
                        .child(SharedString::from(group.game.title().to_string())),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_size(px(theme::TINY_SIZE))
                        .text_color(hex(theme::BODY))
                        .child(format!(
                            "{} · {}",
                            crate::saves::when(&stat.latest),
                            data::format_bytes(stat.size as f64)
                        )),
                ),
        )
    }

    /// One line over one bar: each game's share of the drive, then the rest.
    pub fn storage(&self) -> gpui::Div {
        let mut sizes: Vec<u64> = self.data.stats.values().map(|s| s.size).collect();
        sizes.sort_unstable_by(|a, b| b.cmp(a));
        let used: u64 = sizes.iter().sum();
        let bytes = |n: u64| data::format_bytes(n as f64);
        let drive = self.data.drive;
        let total = drive.map_or(used, |d| d.total).max(1);
        let free = drive.map_or(0, |d| d.free);
        // a sliver still shows
        let part = |n: u64, color: gpui::Rgba| {
            div()
                .w(relative(n as f32 / total as f32))
                .min_w(px(4.))
                .bg(color)
        };
        let mut bar = div()
            .flex()
            .h(px(8.))
            .rounded(px(4.))
            .overflow_hidden()
            .bg(white(0.08));
        for (size, color) in sizes.iter().zip(COLORS) {
            bar = bar.child(part(*size, hex(color)));
        }
        if sizes.len() > COLORS.len() {
            let rest = sizes.iter().skip(COLORS.len()).sum();
            bar = bar.child(part(rest, hex(OTHER_GAMES)));
        }
        if drive.is_some() {
            let other = total.saturating_sub(free).saturating_sub(used);
            bar = bar.child(part(other, hex(OTHER_FILES)));
        }
        let figures = tr_with(
            "saves.storage_used",
            &[("used", bytes(used).into()), ("free", bytes(free).into())],
        );
        div()
            .h(px(STORAGE_HEIGHT))
            .px(px(16.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(theme::SMALL_SIZE))
                    .text_color(hex(theme::SUBTLE))
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child(tr("saves.storage")),
                    )
                    .child(figures),
            )
            .child(bar)
    }
}

/// A filter left on in the Library must not hide a game's saves. The sort
/// and card size stay: they are shared.
fn unfiltered(filters: &mut PageFilters) {
    filters.category = Category::All;
    filters.collection = None;
    filters.sources.clear();
    filters.platforms.clear();
    filters.installed_only = false;
}

impl LibraryPage {
    /// This page is the Saves grid from now on.
    pub(crate) fn show_saves(&mut self) {
        self.saves = Some(SavesMode::default());
        self.loading = true;
        unfiltered(&mut self.filters);
        let category = self.filters.category;
        for (tween, c) in
            self.categories
                .iter_mut()
                .zip([Category::All, Category::Pc, Category::Classics])
        {
            tween.set(if c == category { 1.0 } else { 0.0 }, Instant::now());
        }
    }

    /// The save folder was read.
    pub(crate) fn set_saves(&mut self, data: SaveData, cx: &mut Context<Self>) {
        let Some(saves) = &mut self.saves else { return };
        // the cards are rebuilt only when the games or their figures changed
        self.cards_dirty |= !saves.loaded || saves.data.stats != data.stats;
        saves.data = data;
        saves.loaded = true;
        self.loading = false;
        cx.notify();
    }

    /// The sort and the card size are one setting for Library and Saves:
    /// the other page may have changed them.
    pub(crate) fn follow_stored(&mut self) {
        let stored = PageFilters::stored(&self.shared.db);
        let view: ViewMode = stored.view;
        if view != self.filters.view || stored.sort_by != self.filters.sort_by {
            self.filters.view = view;
            self.filters.sort_by = stored.sort_by;
            self.cards_dirty = true;
        }
    }

    /// Where a card leads.
    pub(super) fn card_event(&self, group: &Presentation) -> NavEvent {
        let route = nav::GameRoute {
            shop: group.catalogue_shop.clone(),
            object_id: group.catalogue_object_id.clone(),
            title: group.game.title().to_string(),
        };
        let Some(saves) = &self.saves else {
            return NavEvent::game(route);
        };
        // the copy whose snapshots the card counts
        let key = custom_order::group_keys(group)
            .into_iter()
            .find(|key| saves.data.stats.contains_key(key));
        match key.as_deref().and_then(|k| k.split_once(':')) {
            Some((shop, object_id)) => NavEvent::Navigate(format!(
                "/saves/{shop}/{object_id}?title={}",
                nav::encode(&route.title)
            )),
            None => NavEvent::game(route),
        }
    }

    pub(super) fn scan_saves(&mut self, cx: &mut Context<Self>) {
        let keys: std::collections::BTreeSet<String> = self
            .groups
            .iter()
            .flat_map(|g| custom_order::group_keys(g))
            .collect();
        let ids: Vec<GameId> = keys
            .iter()
            .filter_map(|key| {
                let (shop, object_id) = key.split_once(':')?;
                crate::saves::supports(shop).then(|| GameId::new(shop, object_id))
            })
            .collect();
        let Some(saves) = &mut self.saves else { return };
        saves.scanning = true;
        cx.notify();
        let weak = cx.entity().downgrade();
        crate::saves::scan_all(ids, move |cx| {
            let _ = weak.update(cx, |this, cx| {
                if let Some(saves) = &mut this.saves {
                    saves.scanning = false;
                }
                cx.notify();
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn an_empty_page_offers_the_step_that_can_work() {
        let step = |problem: Option<&str>| {
            SavesMode {
                data: SaveData {
                    problem: problem.map(hydra_cloud_save::Error::new),
                    ..SaveData::default()
                },
                ..SavesMode::default()
            }
            .next_step()
        };
        assert_eq!(step(Some("local_saves_no_folder")), NextStep::ChooseFolder);
        assert_eq!(step(None), NextStep::Scan);
        assert_eq!(step(Some("local_saves_folder_missing")), NextStep::Nothing);
    }

    proptest! {
        /// The bug: the Library's filters hid games on the Saves page.
        #[test]
        fn no_library_filter_reaches_the_saves_grid(
            category in prop::sample::select(vec!["", "pc", "classics"]),
            collection in prop::option::of("[a-z]{1,8}"),
            sources in prop::collection::vec("[a-z]{1,5}", 0..3),
            platforms in prop::collection::vec("[a-z]{1,5}", 0..3),
            installed_only: bool,
        ) {
            let mut filters = PageFilters {
                sort_by: hydra_core::library::SortBy::Custom,
                view: ViewMode::Large,
                category: Category::parse(category),
                sources,
                platforms,
                installed_only,
                collection,
                query: String::new(),
            };
            unfiltered(&mut filters);
            prop_assert!(filters.category == Category::All);
            prop_assert!(filters.collection.is_none() && !filters.installed_only);
            prop_assert!(filters.sources.is_empty() && filters.platforms.is_empty());
            prop_assert!(filters.view == ViewMode::Large);
            prop_assert!(filters.sort_by == hydra_core::library::SortBy::Custom);
        }
    }
}

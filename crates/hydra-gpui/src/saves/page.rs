//! The sidebar's Saves page: the Library's grid over the games that have
//! snapshots (`library/saves_grid.rs`); a game's own page is its hero over its snapshots.
//! A game without snapshots can be opened (from its hero) and is listed only
//! once it has one.

use std::sync::Arc;
use std::time::Instant;

use super::panel;
use super::reload::Watched;
use crate::Args;
use crate::anim_image::Picture;
use crate::app::tr;
use crate::components::{ButtonTheme, button};
use crate::data;
use crate::data::Shared;
use crate::game::cover_rect;
use crate::game::media::{self, PageImages};
use crate::gradients::paint_vertical;
use crate::library::{LibraryPage, SaveData, Stat};
use crate::nav::{Location, NavEvent};
use crate::theme::{self, black, hex, white};
use crate::ui_thread;
use futures::StreamExt;
use gpui::{
    AnyElement, AppContext, Bounds, Context, Corners, Entity, EventEmitter, FontWeight,
    InteractiveElement, IntoElement, ParentElement, Render, RenderImage, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, canvas, div, point, px, size,
};
use hydra_cloud_save::local;
use hydra_cloud_save::model::GameId;
use hydra_cloud_save::{Ctx, Error};
use hydra_core::library::{Collection, LibraryGame, load_library};
use hydra_downloads::manager::disk_usage;
use hydra_media::images::Loader;
use std::rc::Rc;

const BAR_HEIGHT: f32 = 72.0;
/// A game's pictures, as the Library picks them.
#[derive(Default)]
struct Art {
    hero: Option<String>,
    logo: Option<String>,
}

impl Art {
    fn of(game: &LibraryGame) -> Self {
        let first = |keys: &[&str]| {
            keys.iter()
                .filter_map(|k| game.str(k))
                .find(|url| !url.trim().is_empty())
                .map(data::resolve_source)
        };
        Art {
            hero: first(&[
                "customHeroImageUrl",
                "libraryHeroImageUrl",
                "libraryImageUrl",
            ]),
            logo: first(&["customLogoImageUrl", "logoImageUrl"]),
        }
    }
}

/// The library as the Library page reads it: with the shop's art on each game.
fn games(ctx: &Ctx) -> Result<Vec<LibraryGame>, SharedString> {
    let auth = hydra_core::library_sync::auth_context(&ctx.db);
    load_library(&ctx.db, Collection::All, auth.as_ref()).map_err(|e| e.to_string().into())
}

fn id_of(game: &LibraryGame) -> Option<GameId> {
    Some(GameId::new(game.str("shop")?, game.str("objectId")?))
}

struct Open {
    id: GameId,
    title: SharedString,
    art: Art,
}

pub struct SavesPage {
    /// The Library page over the games with snapshots.
    grid: Entity<LibraryPage>,
    open: Option<Open>,
    watched: Watched,
    /// The open game's banner art, loaded as the game page loads it.
    images: PageImages,
    /// The open game's list changed: the hero's numbers follow.
    _list: Option<Subscription>,
}

impl EventEmitter<NavEvent> for SavesPage {}

/// What the save folder holds for the library's games.
// One folder listing per library game; a game removed from the library
// isn't shown.
pub(crate) fn read() -> SaveData {
    let mut data = SaveData::default();
    let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
        return data;
    };
    let store = match local::open(&ctx) {
        Ok(Some(store)) => store,
        Ok(None) => {
            data.problem = Some(Error::new("local_saves_no_folder"));
            return data;
        }
        Err(error) => {
            data.problem = Some(error);
            return data;
        }
    };
    match games(&ctx) {
        Ok(games) => {
            for id in games.iter().filter_map(id_of) {
                if !super::supports(&id.shop) {
                    continue;
                }
                let Ok(listing) = store.list(&id) else {
                    continue;
                };
                // newest first
                let Some(newest) = listing.entries.first() else {
                    continue;
                };
                let stat = Stat {
                    count: listing.entries.len(),
                    latest: newest.snapshot.created_at.clone(),
                    size: store.disk_size(&id),
                };
                data.stats.insert(id.level_key(), stat);
            }
        }
        Err(error) => data.problem = Some(Error::new(error.to_string())),
    }
    data.drive = local::settings(&ctx)
        .folder
        .and_then(|folder| disk_usage(&folder));
    data
}

/// The art filling its parent under a darkening gradient; `frost`: the
/// blurred copy behind a bar of that height at the bottom.
fn backdrop(
    art: Option<(Picture, f32)>,
    frost: Option<Arc<RenderImage>>,
    radius: f32,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, cx| {
            let corners = Corners::all(px(radius));
            if let Some((image, aspect)) = &art {
                let fit = cover_rect(bounds, *aspect, 0.5);
                let shown = image.frame_in(bounds, window, cx);
                let _ = window.paint_image(bounds, fit, corners, 0.0, shown, 0, false);
            }
            paint_vertical(
                window,
                bounds,
                &[(black(0.0), 0.0), (black(0.2), 0.4), (black(0.85), 1.0)],
                corners,
            );
            if let (Some(frost), Some((_, aspect))) = (&frost, &art) {
                let bar = Bounds {
                    origin: point(bounds.origin.x, bounds.bottom() - px(BAR_HEIGHT)),
                    size: size(bounds.size.width, px(BAR_HEIGHT)),
                };
                let fit = cover_rect(bounds, *aspect, 0.5);
                let _ =
                    window.paint_image(bar, fit, Corners::default(), 0.0, frost.clone(), 0, false);
            }
        },
    )
    .absolute()
    .size_full()
}

fn dim() -> gpui::Rgba {
    theme::with_alpha(hex(theme::BODY), 0.7)
}

impl SavesPage {
    pub fn new(
        shared: Rc<Shared>,
        loader: Loader,
        args: Rc<Args>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (images_tx, mut images_rx) = futures::channel::mpsc::unbounded::<media::Loaded>();
        cx.spawn(async move |this, cx| {
            while let Some(done) = images_rx.next().await {
                let finished = this.update(cx, |s: &mut Self, cx| {
                    s.images.finish(done);
                    cx.notify();
                });
                if finished.is_err() {
                    break;
                }
            }
        })
        .detach();
        let grid = cx.new(|cx| {
            let mut page = LibraryPage::new(shared, loader.clone(), args, window, cx);
            page.show_saves();
            page
        });
        cx.subscribe(&grid, |_, _, event: &NavEvent, cx| cx.emit(event.clone()))
            .detach();
        let mut page = SavesPage {
            grid,
            open: None,
            watched: Watched::default(),
            images: PageImages::new(loader, images_tx),
            _list: None,
        };
        page.set_library(cx);
        page
    }

    /// The library changed.
    pub fn set_library(&mut self, cx: &mut Context<Self>) {
        let groups = crate::app::library();
        self.grid.update(cx, |grid, cx| {
            grid.set_library(groups.to_vec(), groups.len(), cx)
        });
        self.watched.reload.expire();
    }

    /// `/saves`, or `/saves/:shop/:objectId?title=` for one game.
    pub fn open(&mut self, location: &Location, cx: &mut Context<Self>) {
        let segments = location.segments();
        self.open = match segments[..] {
            [shop, object_id, ..] => {
                let id = GameId::new(shop, object_id);
                // Reads the whole library for one game, on a click
                let game = hydra_cloud_save::ctx::try_ctx()
                    .and_then(|ctx| games(&ctx).ok())
                    .and_then(|all| all.into_iter().find(|g| id_of(g).as_ref() == Some(&id)));
                let title = location
                    .param("title")
                    .filter(|t| !t.is_empty())
                    .or_else(|| game.as_ref().and_then(|g| g.str("title")))
                    .unwrap_or(object_id)
                    .to_string();
                Some(Open {
                    art: game.as_ref().map(Art::of).unwrap_or_default(),
                    title: title.into(),
                    id,
                })
            }
            _ => None,
        };
        self._list = self
            .open
            .as_ref()
            .and_then(|open| panel::page_panel(&open.id, cx))
            .map(|list| cx.observe(&list, |_, _, cx| cx.notify()));
        // back on the grid: what was done on the game's page shows
        self.watched.reload.expire();
        self.grid.update(cx, |grid, _| grid.follow_stored());
        cx.notify();
    }

    /// Another page is up: the pictures go.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.images.release(window);
        self.grid.update(cx, |grid, _| grid.release_images(window));
    }

    fn game(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.open.as_ref()?;
        let list = panel::page_panel(&open.id, cx)?;
        let summary = list.read(cx).summary(&open.id);
        let selection = list.update(cx, |l, cx| l.selection_bar(cx));
        // the game page's pictures: the whole art and a blurred copy of it
        let blur_key = open.art.hero.as_ref().map(|url| format!("blur:{url}"));
        if let (Some(url), Some(blur_key)) = (&open.art.hero, &blur_key) {
            self.images.request(url, url, media::Recipe::Full);
            let sigma = crate::game::HERO_BLUR_SIGMA;
            let blur = media::Recipe::Blur { sigma };
            self.images.request(blur_key, url, blur);
        }
        if let Some(url) = &open.art.logo {
            self.images.request(url, url, media::Recipe::Full);
        }
        let hero = open.art.hero.as_ref().and_then(|url| self.images.get(url));
        let logo = open.art.logo.as_ref().and_then(|url| self.images.get(url));
        let art = hero.map(|a| (a.image.clone(), a.aspect()));
        let frost = blur_key
            .and_then(|key| self.images.get(&key))
            .map(|a| a.image.still());
        let name = match logo {
            Some(logo) => {
                let (image, aspect) = (logo.image.still(), logo.aspect());
                div().w(px(300.)).h(px(150.)).child(
                    canvas(
                        |_, _, _| (),
                        move |b, _, window, _| {
                            // contained, at the bottom left
                            let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
                            let (w, h) = if aspect > bw / bh {
                                (bw, bw / aspect)
                            } else {
                                (bh * aspect, bh)
                            };
                            let fit = Bounds {
                                origin: point(b.origin.x, b.origin.y + px(bh - h)),
                                size: size(px(w), px(h)),
                            };
                            let _ = window.paint_image(
                                fit,
                                fit,
                                Corners::default(),
                                0.0,
                                image.clone(),
                                0,
                                false,
                            );
                        },
                    )
                    .size_full(),
                )
            }
            None => div()
                .text_size(px(36.))
                .font_weight(FontWeight::BOLD)
                .text_color(hex(0xffffff))
                .child(open.title.clone()),
        };
        let stat = |label: SharedString, value: String| {
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(px(theme::SMALL_SIZE))
                        .text_color(dim())
                        .child(label),
                )
                .child(div().text_color(hex(0xffffff)).child(value))
        };
        let mut stats = div().flex().gap(px(32.));
        // without snapshots the list below has its own "create" button
        let take = summary.as_ref().filter(|s| s.2.is_some()).map(|_| {
            let id = open.id.clone();
            button("saves-take", ButtonTheme::Primary)
                .glyph("bp-floppy-disk", 16.)
                .label(tr("saves.take"))
                .on_click(move |_, _, _| super::take_now(id.clone()))
        });
        let (id, title) = (open.id.clone(), open.title.to_string());
        let settings = button("saves-settings", ButtonTheme::Dark)
            .glyph("sliders", 16.)
            .label(tr("saves.window_title"))
            .on_click(move |_, _, cx| {
                super::questions::show_settings(id.clone(), title.clone(), cx)
            });
        if let Some((count, disk_size, latest)) = summary {
            stats = stats.child(stat(tr("saves.stat_snapshots"), count.to_string()));
            if let Some(latest) = latest {
                stats = stats
                    .child(stat(tr("saves.stat_disk"), super::size(disk_size)))
                    .child(stat(tr("saves.stat_latest"), latest.to_string()));
            }
        }
        let hero = div()
            .relative()
            .flex_none()
            .h(px(crate::game::HERO_HEIGHT))
            .child(backdrop(art, frost, 0.))
            .child(
                div().absolute().top(px(16.)).left(px(24.)).child(
                    button("saves-back", ButtonTheme::Dark)
                        .glyph("arrow-left", 16.)
                        .label(tr("saves.back"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(NavEvent::Back))),
                ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(24.))
                    .bottom(px(BAR_HEIGHT + 16.))
                    .child(name),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(px(BAR_HEIGHT))
                    .px(px(24.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .bg(black(0.45))
                    .border_t_1()
                    .border_color(white(0.12))
                    .child(stats)
                    .child(div().flex().gap(px(8.)).child(settings).children(take)),
            );
        let page = div()
            .id(SharedString::from(format!(
                "saves-game-{}",
                open.id.level_key()
            )))
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(hero)
            .child(
                div()
                    .flex_none()
                    .px(px(24.))
                    .pt(px(16.))
                    .pb(px(if selection.is_some() { 96. } else { 16. }))
                    .child(list),
            );
        Some(
            div()
                .relative()
                .size_full()
                .child(page)
                .children(selection.map(|bar| {
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(px(24.))
                        .flex()
                        .justify_center()
                        .child(bar)
                }))
                .into_any_element(),
        )
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if !self.watched.reload.start() {
            return;
        }
        let weak = cx.entity().downgrade();
        ui_thread::spawn("saves-page", read, move |data, cx| {
            let _ = weak.update(cx, |s, cx| {
                let fresh = s.watched.reload.finish(Instant::now());
                s.grid.update(cx, |grid, cx| grid.set_saves(data, cx));
                if !fresh {
                    s.load(cx);
                }
                cx.notify();
            });
        });
    }
}

impl Render for SavesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(game) = self.game(cx) {
            self.images.drop_evicted(window);
            return game;
        }
        if self.watched.due(Instant::now(), panel::changes()) {
            self.load(cx);
        }
        // without a box of its own the nested page gets no size: all blank
        div()
            .size_full()
            .child(self.grid.clone())
            .into_any_element()
    }
}

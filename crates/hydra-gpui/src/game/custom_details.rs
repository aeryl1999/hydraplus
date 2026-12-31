//! A custom game's details from IGDB: the game is the one the user picked, or
//! the only one with its title. Without either, the page asks which game it is.

use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::*, px,
};
use hydra_core::api::HydraApi;
use hydra_core::artwork;
use hydra_core::custom_games_sync::SHOP;
use hydra_core::decomp;
use hydra_core::igdb::{self, Link};
use hydra_core::steamgriddb::SteamGridDb;
use hydra_db::{Db, keys};
use hydra_store::steam;
use serde_json::{Map, Value, json};

use super::{GamePage, data};
use crate::app::tr;
use crate::components::{ButtonTheme, button, toast};
use crate::theme::{self, hex};
use crate::title_suggestions::{SuggestionEvent, TitleSuggestions};

/// What the page shows of the IGDB game.
pub struct Details {
    app: Option<steam::AppDetails>,
    hltb: Vec<data::Hltb>,
    similar: Vec<data::Similar>,
}

pub struct Answer {
    request: u64,
    link: Link,
    /// No game could be told by the title alone.
    asks: bool,
    details: Option<Details>,
}

pub struct State {
    request: u64,
    link: Link,
    is_asking: bool,
    pub(super) hero: Option<String>,
    field: Option<Entity<TitleSuggestions>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            request: 0,
            link: Link::Unknown,
            is_asking: false,
            hero: None,
            field: None,
        }
    }
}

struct Units {
    hours: String,
    minutes: String,
}

fn parse(answer: &Value, units: &Units) -> Details {
    let list = |key: &str| {
        answer
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    Details {
        app: parse_app(answer),
        hltb: data::parse_hltb(&list("howLongToBeat"), &units.hours, &units.minutes),
        similar: data::parse_similar(&list("similar"), "steam", ""),
    }
}

/// The game's link, and whether the user has to say which game it is.
fn find_link(db: &Db, api: &HydraApi, object_id: &str, listed: &str) -> (Link, bool) {
    let record: Map<String, Value> = db
        .get_in(keys::GAMES, &keys::game(SHOP, object_id))
        .unwrap_or_default();
    let link = igdb::link(&record);
    if link != Link::Unknown {
        return (link, false);
    }
    let is_added = !record.is_empty();
    let title = record.get("title").and_then(Value::as_str);
    let title = title.unwrap_or(listed);
    let games = match igdb::titles(api, title) {
        Ok(games) => games,
        Err(error) => {
            log::warn!("[igdb] titles: {error}");
            return (link, false);
        }
    };
    let Some(game) = igdb::only_match(&games, title) else {
        return (link, is_added);
    };
    let link = igdb::suggest_link(db, object_id, game.id).unwrap_or_else(|error| {
        log::warn!("[igdb] could not keep the game of {object_id}: {error}");
        Link::Game(game.id)
    });
    (link, false)
}

fn parse_app(answer: &Value) -> Option<steam::AppDetails> {
    let details = answer.get("details")?;
    steam::parse_app_details(&json!({ "0": { "success": true, "data": details } }), 0)
}

fn spare_hero(object_id: &str, app: &steam::AppDetails) -> Option<String> {
    hydra_core::decomp::key_of(object_id)?;
    app.screenshots.first().map(|shot| shot.full.clone())
}

pub(super) fn prefetch(
    db: &Db,
    api: &HydraApi,
    object_id: &str,
) -> (Option<String>, Option<String>) {
    let (link, _) = find_link(db, api, object_id, "");
    let answer = match link {
        Link::Game(id) => igdb::kept_game(db, id).or_else(|| igdb::fetch_game(db, api, id)),
        _ => None,
    };
    own_art(db, object_id, answer.as_ref())
}

fn own_art(db: &Db, object_id: &str, answer: Option<&Value>) -> (Option<String>, Option<String>) {
    let record: Map<String, Value> = db
        .get_in(keys::GAMES, &keys::game(SHOP, object_id))
        .unwrap_or_default();
    let picks = artwork::selection(db, SHOP, object_id);
    let own = |kind| artwork::custom_game_url(&record, picks.as_ref(), kind);
    let hero = own("hero").or_else(|| spare_hero(object_id, &parse_app(answer?)?));
    (hero, own("logo"))
}

fn fetch(
    db: Arc<Db>,
    api: Arc<HydraApi>,
    object_id: String,
    title: String,
    request: u64,
    units: Units,
    tx: data::Tx,
) {
    std::thread::spawn(move || {
        let (link, asks) = find_link(&db, &api, &object_id, &title);
        let send = |details: Option<Details>| {
            let _ = tx.unbounded_send(data::Msg::Custom(Answer {
                request,
                link,
                asks,
                details,
            }));
        };
        let Link::Game(id) = link else {
            return send(None);
        };
        let kept = igdb::kept_game(&db, id);
        if let Some(kept) = &kept {
            send(Some(parse(kept, &units)));
        }
        // a kept answer shows at once; its update is for the next visit
        let answer = igdb::fetch_game(&db, &api, id);
        if kept.is_none() {
            send(answer.map(|answer| parse(&answer, &units)));
        }
    });
}

impl GamePage {
    pub(super) fn fetch_custom_details(&mut self) {
        self.custom.request += 1;
        fetch(
            self.shared.db.clone(),
            self.api.clone(),
            self.route.object_id.clone(),
            self.title.to_string(),
            self.custom.request,
            Units {
                hours: crate::app::i18n().t("game_details.hours"),
                minutes: crate::app::i18n().t("game_details.minutes"),
            },
            self.tx.clone(),
        );
    }

    pub(super) fn fetch_custom_assets(&self) {
        let (db, tx) = (self.shared.db.clone(), self.tx.clone());
        let send = move |assets| {
            let _ = tx.unbounded_send(data::Msg::Assets(assets));
        };
        let client = SteamGridDb::saved(&db, hydra_store::http_client())
            .filter(|_| decomp::is_listing(&self.route.object_id));
        let Some(client) = client else {
            return send(steam::Assets::default());
        };
        let title = self.title.to_string();
        std::thread::spawn(move || {
            let [hero, logo] = client
                .look(&db, &title)
                .inspect_err(|error| log::warn!("[steamgriddb] {title}: {error:?}"))
                .unwrap_or_default();
            send(steam::Assets {
                hero,
                logo,
                ..Default::default()
            });
        });
    }

    pub(super) fn apply_custom_details(&mut self, answer: Answer, cx: &mut Context<Self>) {
        if answer.request != self.custom.request {
            return;
        }
        self.custom.link = answer.link;
        self.custom.is_asking = answer.asks;
        self.clear_details();
        self.custom.hero = answer
            .details
            .as_ref()
            .and_then(|details| spare_hero(&self.route.object_id, details.app.as_ref()?));
        self.apply_custom_art();
        let Some(details) = answer.details else {
            self.details_done = true;
            return;
        };
        self.hltb = Some(details.hltb);
        self.similar = Some(details.similar);
        match details.app {
            Some(app) => {
                self.show_details(Some(app), cx);
                self.update_media_window();
            }
            None => self.details_done = true,
        }
    }

    /// Empties the page's body before another game's details.
    fn clear_details(&mut self) {
        self.details = None;
        self.release_date = SharedString::default();
        self.publisher = SharedString::default();
        self.desc.clear();
        self.desc_expanded = false;
        self.media.clear();
        self.gallery.index = 0;
        self.gallery.track.jump(0.0);
        self.lightbox = None;
        self.hltb = None;
        self.similar = None;
        self.similar_page = 0;
        self.similar_track.jump(0.0);
        for prefix in ["thumb:", "full:", "desc:"] {
            for key in self.images.keys_with_prefix(prefix) {
                self.images.forget(&key);
            }
        }
    }

    /// Keeps the user's answer; `None` says that IGDB does not have the game.
    fn choose_custom_game(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        if let Err(error) = igdb::set_link(&self.shared.db, &self.route.object_id, id) {
            log::error!("[igdb] could not keep the game: {error}");
            toast::error(error.to_string(), cx);
            return;
        }
        self.custom.is_asking = false;
        self.custom.field = None;
        self.fetch_custom_details();
        cx.notify();
    }

    fn match_field(&mut self, cx: &mut Context<Self>) -> Entity<TitleSuggestions> {
        if let Some(field) = &self.custom.field {
            return field.clone();
        }
        let field = cx.new(|cx| TitleSuggestions::new("custom-game-match", cx).only_picks());
        cx.subscribe(&field, |page, _, event: &SuggestionEvent, cx| {
            if let SuggestionEvent::Picked(game) = event {
                page.choose_custom_game(Some(game.id), cx);
            }
        })
        .detach();
        self.custom.field = Some(field.clone());
        field
    }

    /// "Which game is this?": the title search and "It isn't a listed game".
    pub(super) fn render_custom_match(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.route.shop != SHOP || !self.loaded || !self.custom.is_asking {
            return None;
        }
        let field = self.match_field(cx);
        Some(
            div()
                .w_full()
                .p(px(16.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme::white(0.05))
                .bg(hex(theme::BACKGROUND))
                .flex()
                .flex_col()
                .gap(px(16.))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(px(theme::BODY_SIZE))
                                .line_height(px(20.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(hex(theme::BODY))
                                .child(tr("game_details.custom_game_match_title")),
                        )
                        .child(
                            div()
                                .text_size(px(theme::SMALL_SIZE))
                                .line_height(px(18.))
                                .text_color(hex(theme::MUTED))
                                .child(tr("game_details.custom_game_match_description")),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .text_size(px(theme::BODY_SIZE))
                                .text_color(hex(theme::BODY))
                                .child(tr("game_details.custom_game_match_search")),
                        )
                        .child(field),
                )
                .child(
                    div().flex().child(
                        button("custom-game-unlisted", ButtonTheme::Outline)
                            .label(tr("game_details.custom_game_match_unlisted"))
                            .on_click(
                                cx.listener(|page, _, _, cx| page.choose_custom_game(None, cx)),
                            ),
                    ),
                )
                .into_any_element(),
        )
    }

    /// The way to another game.
    pub(super) fn render_custom_change(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.route.shop != SHOP || !self.loaded || self.entry.is_none() {
            return None;
        }
        let change = match self.custom.link {
            Link::Game(_) => tr("game_details.custom_game_match_change"),
            Link::Unlisted if !self.custom.is_asking => tr("game_details.custom_game_match_title"),
            _ => return None,
        };
        Some(
            div()
                .flex()
                .text_size(px(theme::SMALL_SIZE))
                .line_height(px(16.))
                .text_color(hex(theme::SUBTLE))
                .child(
                    div()
                        .id("custom-game-change")
                        .cursor_pointer()
                        .underline()
                        .hover(|s| s.text_color(hex(theme::MUTED)))
                        .on_click(cx.listener(|page, _, _, cx| {
                            page.custom.is_asking = !page.custom.is_asking;
                            cx.notify();
                        }))
                        .child(change),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hovering_loads_the_art_the_page_shows() {
        let folder = std::env::temp_dir().join(format!("hydra-hover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        let db = Db::open(&folder).unwrap();
        let id = decomp::add(&db, "dec0de50-1234-8123-8123", "Ys", None).unwrap();
        let shot =
            json!({ "id": 1, "path_thumbnail": "https://small", "path_full": "https://shot" });
        let answer = json!({ "details": { "name": "Ys", "screenshots": [shot] } });
        let art = || own_art(&db, &id, Some(&answer));
        assert_eq!(art(), (Some("https://shot".into()), None));
        for (kind, url) in [("hero", "https://hero"), ("logo", "https://logo")] {
            artwork::set_selection(&db, SHOP, &id, kind, Some((url, 1)));
        }
        assert_eq!(
            art(),
            (Some("https://hero".into()), Some("https://logo".into()))
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }
}

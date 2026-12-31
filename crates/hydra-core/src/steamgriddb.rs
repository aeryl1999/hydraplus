use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use hydra_db::{Db, keys};
use reqwest::blocking::Client;
use reqwest::header::RETRY_AFTER;
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::achievement_formats::now_ms;
use crate::artwork::{self, ArtworkItem, ArtworkPage};
use crate::custom_games_sync::SHOP;
use crate::{decomp, igdb};

pub const PREFERENCE: &str = "steamGridDbApiKey";
pub const KEY_PAGE: &str = "https://www.steamgriddb.com/profile/preferences/api";
const API: &str = "https://www.steamgriddb.com/api/v2";
const GAP: Duration = Duration::from_millis(250);
const KEEP_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const PAUSE_SECS: u64 = 10 * 60;
const MAX_PAUSE_SECS: u64 = 60 * 60;
const PAUSE_KEY: &str = "steamgriddb-pause";
pub const BANNER_PREFERENCE: &str = "steamGridDbBannerWidth";
pub const BANNER_WIDTHS: [u64; 3] = [1600, 1920, 3840];
const DEFAULT_WIDTH: u64 = 1920;
const ARTWORK: [&str; 3] = ["hero", "logo", "icon"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    Invalid,
    Unreachable,
}

pub struct SteamGridDb {
    http: Client,
    api: String,
    key: String,
    gap: Duration,
}

pub fn saved_key(db: &Db) -> Option<String> {
    db.get::<Value>(keys::USER_PREFERENCES)?
        .get(PREFERENCE)?
        .as_str()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

fn missing(db: &Db, object_id: &str) -> Vec<&'static str> {
    let Some(game) = db.get_in(keys::GAMES, &keys::game(SHOP, object_id)) else {
        return Vec::new();
    };
    let picks = artwork::selection(db, SHOP, object_id);
    ARTWORK
        .into_iter()
        .filter(|kind| artwork::custom_game_url(&game, picks.as_ref(), kind).is_none())
        .collect()
}

#[derive(Serialize, Deserialize)]
struct Known {
    updated_at: i64,
    game: Option<i64>,
    best: Option<i64>,
    art: BTreeMap<String, Option<(String, i64)>>,
}

impl Known {
    fn key(title: &str) -> String {
        format!("steamgriddb-title:{}", igdb::letters(title))
    }

    fn load(db: &Db, title: &str) -> Option<Self> {
        db.get_in(keys::CATALOGUE_NAMES_CACHE, &Self::key(title))
            .filter(|known: &Self| is_recent(known.updated_at))
    }

    fn store(&self, db: &Db, title: &str) {
        let _ = db.put_in(keys::CATALOGUE_NAMES_CACHE, &Self::key(title), self);
    }
}

#[derive(Serialize, Deserialize)]
struct KnownPage {
    updated_at: i64,
    items: Vec<ArtworkItem>,
}

fn is_recent(updated_at: i64) -> bool {
    (0..KEEP_MS).contains(&(now_ms() - updated_at))
}

fn one_title_at_a_time() -> MutexGuard<'static, ()> {
    static ASKING: Mutex<()> = Mutex::new(());
    ASKING.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn banner_width(db: &Db) -> u64 {
    db.get::<Value>(keys::USER_PREFERENCES)
        .and_then(|prefs| prefs.get(BANNER_PREFERENCE)?.as_u64())
        .filter(|width| BANNER_WIDTHS.contains(width))
        .unwrap_or(DEFAULT_WIDTH)
}

fn pick(body: &Value, wanted: Option<u64>) -> Option<ArtworkItem> {
    let list = body.get("data")?.as_array()?;
    let width = |item: &&Value| item.get("width").and_then(Value::as_u64);
    let item = match wanted {
        Some(wanted) => list
            .iter()
            .min_by_key(|item| width(item).map_or(u64::MAX, |width| width.abs_diff(wanted))),
        None => list
            .iter()
            .find(|item| width(item).is_some_and(|width| width <= DEFAULT_WIDTH))
            .or(list.first()),
    }?;
    artwork::items(&json!({ "data": [item] })).pop()
}

fn pause_secs(header: Option<&str>) -> u64 {
    header
        .and_then(|secs| secs.trim().parse().ok())
        .unwrap_or(PAUSE_SECS)
        .clamp(1, MAX_PAUSE_SECS)
}

fn is_paused(db: &Db) -> bool {
    db.get_in::<i64>(keys::CATALOGUE_NAMES_CACHE, PAUSE_KEY)
        .is_some_and(|until| (1..=MAX_PAUSE_SECS as i64 * 1000).contains(&(until - now_ms())))
}

fn wait_turn(gap: Duration) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = *last {
        std::thread::sleep(gap.saturating_sub(at.elapsed()));
    }
    *last = Some(Instant::now());
}

impl SteamGridDb {
    pub fn new(http: Client, key: &str) -> Self {
        Self {
            http,
            api: API.into(),
            key: key.trim().into(),
            gap: GAP,
        }
    }

    pub fn saved(db: &Db, http: Client) -> Option<Self> {
        saved_key(db).map(|key| Self::new(http, &key))
    }

    fn get(&self, db: &Db, path: [&str; 3], query: &[(&str, &str)]) -> Result<Value, KeyError> {
        let mut url = Url::parse(&self.api).map_err(|_| KeyError::Unreachable)?;
        url.path_segments_mut()
            .map_err(|()| KeyError::Unreachable)?
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        if is_paused(db) {
            return Err(KeyError::Unreachable);
        }
        wait_turn(self.gap);
        let answer =
            self.http
                .get(url)
                .bearer_auth(&self.key)
                .send()
                .map_err(|error| match error.is_builder() {
                    true => KeyError::Invalid,
                    false => KeyError::Unreachable,
                })?;
        match answer.status() {
            StatusCode::UNAUTHORIZED => Err(KeyError::Invalid),
            StatusCode::TOO_MANY_REQUESTS => {
                let header = answer.headers().get(RETRY_AFTER);
                let secs = pause_secs(header.and_then(|value| value.to_str().ok()));
                let until = now_ms() + secs as i64 * 1000;
                let _ = db.put_in(keys::CATALOGUE_NAMES_CACHE, PAUSE_KEY, &until);
                Err(KeyError::Unreachable)
            }
            StatusCode::NOT_FOUND => Ok(Value::Null),
            status if status.is_success() => answer.json().map_err(|_| KeyError::Unreachable),
            _ => Err(KeyError::Unreachable),
        }
    }

    fn search(&self, db: &Db, title: &str) -> Result<Value, KeyError> {
        self.get(db, ["search", "autocomplete", title], &[])
    }

    pub fn check(&self, db: &Db) -> Result<(), KeyError> {
        self.search(db, "Hydra").map(|_| ())
    }

    fn known(&self, db: &Db, title: &str) -> Result<Known, KeyError> {
        if let Some(known) = Known::load(db, title) {
            return Ok(known);
        }
        let found = self.search(db, title)?;
        let games = || {
            let list = found.get("data").and_then(Value::as_array);
            list.into_iter().flatten()
        };
        let id = |game: &Value| game.get("id")?.as_i64();
        let game = games()
            .find(|game| {
                let name = game.get("name").and_then(Value::as_str);
                name.is_some_and(|name| igdb::same_title(name, title))
            })
            .and_then(id);
        let known = Known {
            updated_at: now_ms(),
            game,
            best: game.or_else(|| games().find_map(id)),
            art: BTreeMap::new(),
        };
        known.store(db, title);
        Ok(known)
    }

    fn list(&self, db: &Db, game: i64, asset_type: &str, page: usize) -> Result<Value, KeyError> {
        let page = page.to_string();
        let mut query = vec![("nsfw", "false"), ("types", "static"), ("page", &page)];
        for filter in artwork::filters(asset_type) {
            query.push(filter);
        }
        let path = [artwork::kind(asset_type), "game", &game.to_string()];
        self.get(db, path, &query)
    }

    fn first(
        &self,
        db: &Db,
        game: i64,
        asset_type: &str,
        width: Option<u64>,
    ) -> Result<Option<(String, i64)>, KeyError> {
        let body = self.list(db, game, asset_type, 0)?;
        Ok(pick(&body, width).map(|item| (item.renderable_url(asset_type).to_string(), item.id)))
    }

    pub fn page(
        &self,
        db: &Db,
        title: &str,
        asset_type: &str,
        page: usize,
    ) -> Result<ArtworkPage, KeyError> {
        let _one = one_title_at_a_time();
        let answer = |items: Vec<ArtworkItem>| ArtworkPage {
            has_more: items.len() >= artwork::PAGE_SIZE,
            items,
            stale: false,
        };
        if igdb::letters(title).is_empty() {
            return Ok(answer(Vec::new()));
        }
        let Some(game) = self.known(db, title)?.best else {
            return Ok(answer(Vec::new()));
        };
        let key = format!("steamgriddb-page:{game}:{asset_type}:{page}");
        let kept: Option<KnownPage> = db.get_in(keys::CATALOGUE_NAMES_CACHE, &key);
        if let Some(kept) = kept.filter(|kept| is_recent(kept.updated_at)) {
            return Ok(answer(kept.items));
        }
        let items = artwork::items(&self.list(db, game, asset_type, page)?);
        let known = KnownPage {
            updated_at: now_ms(),
            items,
        };
        let _ = db.put_in(keys::CATALOGUE_NAMES_CACHE, &key, &known);
        Ok(answer(known.items))
    }

    fn art(
        &self,
        db: &Db,
        title: &str,
        known: &mut Known,
        asset_type: &str,
    ) -> Result<Option<(String, i64)>, KeyError> {
        let Some(game) = known.game else {
            return Ok(None);
        };
        let width = (asset_type == "hero").then(|| banner_width(db));
        let kept = match width {
            Some(width) => format!("{asset_type}-{width}"),
            None => asset_type.into(),
        };
        if let Some(art) = known.art.get(&kept) {
            return Ok(art.clone());
        }
        let found = self.first(db, game, asset_type, width)?;
        known.art.insert(kept, found.clone());
        known.store(db, title);
        Ok(found)
    }

    pub fn look(&self, db: &Db, title: &str) -> Result<[Option<String>; 2], KeyError> {
        let _one = one_title_at_a_time();
        let mut known = self.known(db, title)?;
        let mut url = |kind| Ok(self.art(db, title, &mut known, kind)?.map(|(url, _)| url));
        Ok([url("hero")?, url("logo")?])
    }

    pub fn fill(&self, db: &Db, object_id: &str, title: &str) -> Result<bool, KeyError> {
        let _one = one_title_at_a_time();
        let wanted = missing(db, object_id);
        if wanted.is_empty() {
            return Ok(false);
        }
        let mut known = self.known(db, title)?;
        let mut is_filled = false;
        for asset_type in wanted {
            let Some((url, id)) = self.art(db, title, &mut known, asset_type)? else {
                continue;
            };
            if missing(db, object_id).contains(&asset_type) {
                artwork::set_selection(db, SHOP, object_id, asset_type, Some((&url, id)));
                is_filled = true;
            }
        }
        Ok(is_filled)
    }

    pub fn fill_library(&self, db: &Db) -> usize {
        let games: Vec<(String, String)> = db
            .values::<Map<String, Value>>(keys::GAMES)
            .unwrap_or_default()
            .iter()
            .filter(|game| game.get("isDeleted").and_then(Value::as_bool) != Some(true))
            .filter_map(|game| {
                let text = |name: &str| game.get(name)?.as_str();
                let id = text("objectId").filter(|id| decomp::key_of(id).is_some())?;
                (text("shop") == Some(SHOP)).then(|| Some((id.into(), text("title")?.into())))?
            })
            .collect();
        let mut filled = 0;
        for (object_id, title) in games {
            if saved_key(db).as_deref() != Some(&self.key) {
                break;
            }
            match self.fill(db, &object_id, &title) {
                Ok(is_filled) => filled += usize::from(is_filled),
                Err(error) => {
                    log::warn!("[steamgriddb] {title}: {error:?}");
                    break;
                }
            }
        }
        filled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam_import::temp_db;
    use proptest::prelude::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    const GOOD: &str = "good";

    #[derive(Clone)]
    struct Server {
        api: String,
        asked: Arc<Mutex<Vec<String>>>,
    }

    fn serve(names: Vec<String>, status: Option<u16>) -> Server {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut first, mut line, mut allowed) = (String::new(), String::new(), false);
                let _ = reader.read_line(&mut first);
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    allowed |= line
                        .trim()
                        .eq_ignore_ascii_case(&format!("authorization: Bearer {GOOD}"));
                    line.clear();
                }
                let path = first.split(' ').nth(1).unwrap_or_default().to_string();
                let data: Vec<Value> = if path.starts_with("/search/") {
                    names
                        .iter()
                        .enumerate()
                        .map(|(i, name)| json!({ "id": i + 1, "name": name }))
                        .collect()
                } else {
                    let place = path.split('?').next().unwrap();
                    let art = |width: u64| {
                        let size = match width {
                            1920 => String::new(),
                            width => format!("?w={width}"),
                        };
                        let url = format!("https://art{place}{size}");
                        json!({ "id": 7, "url": url, "thumb": "", "width": width })
                    };
                    match place.starts_with("/heroes/") {
                        true => [3840, 1920, 1600].map(art).to_vec(),
                        false => vec![art(1920)],
                    }
                };
                let status = status.unwrap_or(if allowed { 200 } else { 401 });
                let body = json!({ "success": status == 200, "data": data }).to_string();
                seen.lock().unwrap().push(path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Server { api, asked }
    }

    fn client(server: &Server, key: &str) -> SteamGridDb {
        SteamGridDb {
            api: server.api.clone(),
            gap: Duration::ZERO,
            ..SteamGridDb::new(Client::new(), key)
        }
    }

    fn art(db: &Db, id: &str, kind: &str) -> Option<String> {
        let game = db.get_in(keys::GAMES, &keys::game(SHOP, id))?;
        artwork::custom_game_url(&game, artwork::selection(db, SHOP, id).as_ref(), kind)
    }

    fn decomp_game(db: &Db, title: &str) -> String {
        crate::decomp::add(db, "dec0de50-1234-8123-8123", title, None).unwrap()
    }

    #[test]
    fn a_key_is_good_only_when_steamgriddb_accepts_it() {
        let db = temp_db("griddb-check");
        let server = serve(vec![], None);
        assert_eq!(client(&server, " good\n").check(&db), Ok(()));
        for bad in ["wrong", "caf\u{e9}", "a\nb"] {
            assert_eq!(
                client(&server, bad).check(&db),
                Err(KeyError::Invalid),
                "{bad}"
            );
        }
    }

    #[test]
    fn an_answer_that_says_nothing_about_the_key_does_not_blame_it() {
        for status in [403, 429, 500, 503] {
            let db = temp_db("griddb-status");
            let server = serve(vec![], Some(status));
            assert_eq!(client(&server, GOOD).check(&db), Err(KeyError::Unreachable));
        }
        let db = temp_db("griddb-closed");
        let closed = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        let server = Server {
            api: format!("http://{}", closed.unwrap()),
            asked: Default::default(),
        };
        assert_eq!(client(&server, GOOD).check(&db), Err(KeyError::Unreachable));
    }

    #[test]
    fn a_game_gets_the_art_of_the_same_title() {
        let db = temp_db("griddb-same");
        let server = serve(vec!["Ys Origin".into(), "Ys: II / X".into()], None);
        let id = decomp_game(&db, "Ys II/X");
        assert_eq!(client(&server, GOOD).fill(&db, &id, "Ys II/X"), Ok(true));
        assert!(server.asked.lock().unwrap()[0].ends_with("/Ys%20II%2FX"));
        for (kind, place) in [("hero", "heroes"), ("logo", "logos"), ("icon", "icons")] {
            assert_eq!(
                art(&db, &id, kind),
                Some(format!("https://art/{place}/game/2"))
            );
        }
    }

    #[test]
    fn art_the_user_picked_stays() {
        let db = temp_db("griddb-picked");
        let server = serve(vec!["Ys".into()], None);
        let id = decomp_game(&db, "Ys");
        artwork::set_selection(&db, SHOP, &id, "hero", Some(("https://mine", 1)));
        assert_eq!(client(&server, GOOD).fill(&db, &id, "Ys"), Ok(true));
        assert_eq!(art(&db, &id, "hero").as_deref(), Some("https://mine"));
        assert!(art(&db, &id, "logo").is_some());
        let before = server.asked.lock().unwrap().len();
        assert_eq!(client(&server, GOOD).fill(&db, &id, "Ys"), Ok(false));
        assert_eq!(server.asked.lock().unwrap().len(), before);
    }

    #[test]
    fn a_saved_key_fills_decomp_games_only() {
        let db = temp_db("griddb-library");
        let server = serve(vec!["Ys".into()], None);
        let id = decomp_game(&db, "Ys");
        let removed = decomp_game(&db, "Ys");
        crate::library_actions::update_game_record(&db, &keys::game(SHOP, &removed), |game| {
            game.insert("isDeleted".into(), json!(true));
        })
        .unwrap();
        let other = uuid::Uuid::new_v4().to_string();
        crate::scan::add_custom_game_as(&db, &other, "Ys", None).unwrap();
        db.put(keys::USER_PREFERENCES, &json!({ PREFERENCE: GOOD }))
            .unwrap();
        assert_eq!(client(&server, GOOD).fill_library(&db), 1);
        assert!(art(&db, &id, "hero").is_some());
        assert_eq!(art(&db, &removed, "hero"), None);
        assert_eq!(art(&db, &other, "hero"), None);
    }

    #[test]
    fn a_removed_key_stops_the_search() {
        let db = temp_db("griddb-removed");
        let server = serve(vec!["Ys".into()], None);
        decomp_game(&db, "Ys");
        assert_eq!(client(&server, GOOD).fill_library(&db), 0);
        assert!(server.asked.lock().unwrap().is_empty());
    }

    #[test]
    fn only_a_stored_key_is_used() {
        let db = temp_db("griddb-saved");
        for (value, expected) in [
            (json!({}), None),
            (json!({ PREFERENCE: null }), None),
            (json!({ PREFERENCE: " " }), None),
            (json!({ PREFERENCE: GOOD }), Some(GOOD)),
        ] {
            db.put(keys::USER_PREFERENCES, &value).unwrap();
            let saved = SteamGridDb::saved(&db, Client::new());
            assert_eq!(saved.as_ref().map(|s| s.key.as_str()), expected);
        }
    }

    #[test]
    fn a_list_to_choose_from_is_asked_once() {
        let db = temp_db("griddb-list");
        let server = serve(vec!["Ys Origin".into(), "Ys".into()], None);
        let list = |title: &str, kind: &str| {
            let page = client(&server, GOOD).page(&db, title, kind, 0).unwrap();
            page.items.into_iter().map(|i| i.url).collect::<Vec<_>>()
        };
        let heroes = |game: u8| {
            ["?w=3840", "", "?w=1600"].map(|size| format!("https://art/heroes/game/{game}{size}"))
        };
        assert_eq!(list("Ys", "hero"), heroes(2));
        assert_eq!(list("Ys", "grid"), ["https://art/grids/game/2"]);
        assert_eq!(
            (list("Ys", "hero"), count(&server)),
            (list("YS", "hero"), 3)
        );
        assert_eq!(list("origin", "hero"), heroes(1));
        assert_eq!(list("?!", "hero"), [""; 0]);
        assert_eq!(count(&server), 5);
        let id = decomp_game(&db, "origin");
        assert_eq!(client(&server, GOOD).fill(&db, &id, "origin"), Ok(false));
        assert_eq!(count(&server), 5);
    }

    fn banner(id: i64, width: u64) -> Value {
        json!({ "id": id, "url": format!("https://art/{width}"), "width": width })
    }

    fn picked(list: &[Value], width: u64) -> Option<i64> {
        pick(&json!({ "data": list }), Some(width)).map(|item| item.id)
    }

    #[test]
    fn a_missing_size_gives_the_nearest_one() {
        let (small, large) = (banner(1, 1600), banner(2, 3840));
        assert_eq!(picked(&[large.clone(), small.clone()], 1920), Some(1));
        assert_eq!(picked(&[small, banner(3, 1920)], 3840), Some(3));
        assert_eq!(picked(&[large, banner(3, 1920)], 1600), Some(3));
        let unknown = json!({ "id": 4, "url": "https://a" });
        assert_eq!(picked(&[unknown.clone(), banner(1, 1600)], 3840), Some(1));
        assert_eq!(picked(&[unknown], 1920), Some(4));
        assert_eq!(picked(&[], 1920), None);
    }

    #[test]
    fn only_an_offered_banner_width_is_used() {
        let db = temp_db("griddb-width");
        assert_eq!(banner_width(&db), 1920);
        for (value, expected) in [
            (json!(1600), 1600),
            (json!(3840), 3840),
            (json!(7), 1920),
            (json!("x"), 1920),
            (json!(null), 1920),
        ] {
            db.put(keys::USER_PREFERENCES, &json!({ BANNER_PREFERENCE: value }))
                .unwrap();
            assert_eq!(banner_width(&db), expected);
        }
    }

    #[test]
    fn a_new_width_changes_new_banners_only() {
        let db = temp_db("griddb-resize");
        let server = serve(vec!["Ys".into()], None);
        let (old, new) = (decomp_game(&db, "Ys"), decomp_game(&db, "Ys"));
        let set = |width: u64| {
            db.put(keys::USER_PREFERENCES, &json!({ BANNER_PREFERENCE: width }))
                .unwrap()
        };
        set(1600);
        assert_eq!(client(&server, GOOD).fill(&db, &old, "Ys"), Ok(true));
        let before = art(&db, &old, "hero");
        assert!(before.as_ref().unwrap().ends_with("?w=1600"));
        set(3840);
        assert_eq!(client(&server, GOOD).fill(&db, &new, "Ys"), Ok(true));
        assert!(art(&db, &new, "hero").unwrap().ends_with("?w=3840"));
        assert_eq!(client(&server, GOOD).fill(&db, &old, "Ys"), Ok(false));
        assert_eq!(art(&db, &old, "hero"), before);
        assert_eq!(count(&server), 5);
    }

    fn count(server: &Server) -> usize {
        server.asked.lock().unwrap().len()
    }

    #[test]
    fn a_known_title_is_not_asked_again() {
        let db = temp_db("griddb-known");
        let server = serve(vec!["Ys".into()], None);
        let (first, second) = (decomp_game(&db, "Ys"), decomp_game(&db, "YS!"));
        assert_eq!(client(&server, GOOD).fill(&db, &first, "Ys"), Ok(true));
        assert_eq!(count(&server), 4);
        assert_eq!(client(&server, GOOD).fill(&db, &second, "YS!"), Ok(true));
        assert_eq!(count(&server), 4);
        assert_eq!(art(&db, &second, "icon"), art(&db, &first, "icon"));
    }

    #[test]
    fn a_game_looked_at_gets_the_same_art_when_added() {
        let db = temp_db("griddb-look");
        let server = serve(vec!["Ys".into()], None);
        let [hero, logo] = client(&server, GOOD).look(&db, "Ys").unwrap();
        assert!(hero.is_some() && logo.is_some());
        assert_eq!(count(&server), 3);
        let id = decomp_game(&db, "Ys");
        assert_eq!(client(&server, GOOD).fill(&db, &id, "Ys"), Ok(true));
        assert_eq!((art(&db, &id, "hero"), art(&db, &id, "logo")), (hero, logo));
        assert_eq!(count(&server), 4);
        let other = client(&server, GOOD).look(&db, "Ys Origin");
        assert_eq!(other, Ok([None, None]));
    }

    #[test]
    fn games_filled_at_once_share_one_search() {
        let db = temp_db("griddb-once");
        let server = serve(vec!["Ys".into()], None);
        let ids = [0; 4].map(|_| decomp_game(&db, "Ys"));
        std::thread::scope(|scope| {
            for id in &ids {
                scope.spawn(|| client(&server, GOOD).fill(&db, id, "Ys").unwrap());
            }
        });
        assert_eq!(count(&server), 4);
    }

    #[test]
    fn an_old_answer_is_asked_again() {
        let db = temp_db("griddb-old");
        let server = serve(vec!["Zelda".into()], None);
        let id = decomp_game(&db, "Ys");
        let fill = || client(&server, GOOD).fill(&db, &id, "Ys");
        assert_eq!((fill(), fill()), (Ok(false), Ok(false)));
        assert_eq!(count(&server), 1);
        let mut known = Known::load(&db, "Ys").unwrap();
        known.updated_at -= KEEP_MS;
        known.store(&db, "Ys");
        assert_eq!(fill(), Ok(false));
        assert_eq!(count(&server), 2);
    }

    #[test]
    fn a_failed_answer_is_not_kept() {
        let db = temp_db("griddb-failed");
        let id = decomp_game(&db, "Ys");
        let broken = serve(vec!["Ys".into()], Some(500));
        assert!(client(&broken, GOOD).fill(&db, &id, "Ys").is_err());
        let server = serve(vec!["Ys".into()], None);
        assert_eq!(client(&server, GOOD).fill(&db, &id, "Ys"), Ok(true));
    }

    #[test]
    fn too_many_requests_stops_every_call_until_the_pause_ends() {
        let db = temp_db("griddb-limit");
        let id = decomp_game(&db, "Ys");
        let server = serve(vec!["Ys".into()], Some(429));
        for _ in 0..3 {
            assert!(client(&server, GOOD).fill(&db, &id, "Ys").is_err());
            assert!(client(&server, GOOD).check(&db).is_err());
        }
        assert_eq!(count(&server), 1);
        db.put_in(keys::CATALOGUE_NAMES_CACHE, PAUSE_KEY, &now_ms())
            .unwrap();
        let _ = client(&server, GOOD).check(&db);
        assert_eq!(count(&server), 2);
    }

    #[test]
    fn calls_keep_their_distance() {
        let db = temp_db("griddb-gap");
        let server = serve(vec!["Ys".into()], None);
        let id = decomp_game(&db, "Ys");
        let slow = SteamGridDb {
            gap: Duration::from_millis(60),
            ..client(&server, GOOD)
        };
        let started = Instant::now();
        assert_eq!(slow.fill(&db, &id, "Ys"), Ok(true));
        assert!(started.elapsed() >= Duration::from_millis(180));
    }

    proptest! {
        #[test]
        fn a_pause_is_never_endless(header in ".{0,12}", secs: u64) {
            for header in [None, Some(header.as_str()), Some(secs.to_string().as_str())] {
                prop_assert!((1..=MAX_PAUSE_SECS).contains(&pause_secs(header)));
            }
            prop_assert_eq!(pause_secs(Some("90")), 90);
        }

        #[test]
        fn a_banner_of_the_chosen_size_is_always_taken(
            widths in prop::collection::vec(prop::sample::select(vec![1600u64, 1920, 2560, 3840]), 1..12),
            at in 0usize..3,
        ) {
            let wanted = BANNER_WIDTHS[at];
            let list: Vec<Value> = (0..).zip(&widths).map(|(id, w)| banner(id, *w)).collect();
            let first = widths.iter().position(|w| *w == wanted);
            let found = picked(&list, wanted);
            prop_assert!(found.is_some());
            if let Some(first) = first {
                prop_assert_eq!(found, Some(first as i64));
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]
        #[test]
        fn a_different_title_never_gives_art(found in "[a-z]{1,8}", title in "[a-z]{1,8}") {
            prop_assume!(found != title);
            let db = temp_db("griddb-other");
            let server = serve(vec![found], None);
            let id = decomp_game(&db, &title);
            prop_assert_eq!(client(&server, GOOD).fill(&db, &id, &title), Ok(false));
            prop_assert_eq!(art(&db, &id, "hero"), None);
        }
    }
}

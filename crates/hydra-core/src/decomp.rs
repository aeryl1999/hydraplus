use std::cmp::Reverse;
use std::collections::HashMap;
use std::io::Read;
use std::sync::Mutex;
use std::time::Duration;

use flate2::read::GzDecoder;
use hydra_db::{Db, keys};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::achievement_formats::now_ms;
use crate::artwork::{self, AssetChange};
use crate::custom_games_sync::SHOP;
use crate::{library, scan};

const URL: &str = "https://tanookistudios.com/decomp-buddy/catalog.json";
const CACHE_KEY: &str = "decomp-all";
const CACHE_MS: i64 = 24 * 60 * 60 * 1000;
const TIMEOUT: Duration = Duration::from_secs(120);
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const ID_PREFIX: &str = "dec0de50-";
const KEY_LEN: usize = 23;
static CONSOLES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Game {
    pub key: String,
    pub title: String,
    pub console: String,
    pub genres: Vec<String>,
    pub cover: Option<String>,
    pub stars: u64,
}

#[derive(Serialize, Deserialize)]
struct Cache {
    updated_at: i64,
    games: Vec<Game>,
}

#[derive(Deserialize)]
struct Feed {
    games: Vec<Project>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    title: Option<String>,
    console: Option<String>,
    genres: Option<Vec<String>>,
    boxart_url: Option<String>,
    stars: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Popularity,
    TitleAsc,
    TitleDesc,
}

pub struct Query<'a> {
    pub title: &'a str,
    pub consoles: &'a [String],
    pub genres: &'a [String],
    pub sort: Sort,
}

fn letters(text: &str) -> String {
    library::search_key(text)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

fn game_title(title: &str) -> &str {
    let title = title.trim();
    if !title.ends_with(')') {
        return title;
    }
    let mut depth = 0;
    for (at, c) in title.char_indices().rev() {
        match c {
            ')' => depth += 1,
            '(' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            let game = title[..at].trim_end();
            let label = title[at + 1..title.len() - 1].trim();
            let year = label.len() == 4 && label.bytes().all(|b| b.is_ascii_digit());
            return if game.is_empty() || year || label == "Japan" {
                title
            } else {
                game
            };
        }
    }
    title
}

fn key_for(console: &str, title: &str) -> String {
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{console}|{}", letters(title)))
    );
    format!(
        "{ID_PREFIX}{}-8{}-8{}",
        &digest[..4],
        &digest[4..7],
        &digest[7..10]
    )
}

pub fn key_of(object_id: &str) -> Option<&str> {
    if object_id.len() != KEY_LEN {
        uuid::Uuid::parse_str(object_id).ok()?;
    }
    let key = object_id.get(..KEY_LEN)?;
    (key.starts_with(ID_PREFIX) && key.as_bytes()[14] == b'8').then_some(key)
}

fn new_id(key: &str) -> String {
    format!("{key}{}", &uuid::Uuid::new_v4().to_string()[KEY_LEN..])
}

fn games(mut projects: Vec<Project>) -> Vec<Game> {
    projects.sort_by_key(|p| Reverse(p.stars.unwrap_or(0)));
    let mut out: Vec<Game> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    for project in projects {
        let (Some(title), Some(console)) = (project.title, project.console) else {
            continue;
        };
        let title = game_title(&title);
        if title.is_empty() {
            continue;
        }
        let key = key_for(&console, title);
        let cover = project.boxart_url.filter(|u| u.starts_with("https://"));
        let genres = project.genres.unwrap_or_default();
        let stars = project.stars.unwrap_or(0);
        if let Some(&at) = known.get(&key) {
            let game = &mut out[at];
            game.stars += stars;
            game.cover = game.cover.take().or(cover);
            for genre in genres {
                if !game.genres.contains(&genre) {
                    game.genres.push(genre);
                }
            }
            continue;
        }
        known.insert(key.clone(), out.len());
        out.push(Game {
            key,
            title: title.to_string(),
            console,
            genres,
            cover,
            stars,
        });
    }
    out
}

fn download() -> Result<Vec<Game>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(URL)
        .header("Accept-Encoding", "gzip")
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?;
    let gzip = response
        .headers()
        .get("content-encoding")
        .is_some_and(|v| v.as_bytes() == b"gzip");
    let body: Box<dyn Read> = if gzip {
        Box::new(GzDecoder::new(response))
    } else {
        Box::new(response)
    };
    let mut text = Vec::new();
    body.take(MAX_BYTES)
        .read_to_end(&mut text)
        .map_err(|e| e.to_string())?;
    let feed: Feed = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    let games = games(feed.games);
    if games.is_empty() {
        return Err("no games in the Decomp Buddy list".into());
    }
    Ok(games)
}

fn cached(db: &Db) -> Option<Cache> {
    db.get_in(keys::CATALOGUE_NAMES_CACHE, CACHE_KEY)
}

fn is_fresh(cache: &Cache) -> bool {
    (0..CACHE_MS).contains(&(now_ms() - cache.updated_at))
}

pub fn stored(db: &Db) -> Option<(Vec<Game>, bool)> {
    cached(db).map(|cache| {
        let fresh = is_fresh(&cache);
        (cache.games, fresh)
    })
}

pub fn update(db: &Db) -> Result<Vec<Game>, String> {
    static DOWNLOADING: Mutex<()> = Mutex::new(());
    let _one = DOWNLOADING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((games, true)) = stored(db) {
        return Ok(games);
    }
    Ok(keep(db, download()?))
}

fn keep(db: &Db, games: Vec<Game>) -> Vec<Game> {
    let cache = Cache {
        updated_at: now_ms(),
        games,
    };
    let _ = db.put_in(keys::CATALOGUE_NAMES_CACHE, CACHE_KEY, &cache);
    *CONSOLES.lock().unwrap_or_else(|e| e.into_inner()) = None;
    cache.games
}

pub fn is_listing(object_id: &str) -> bool {
    key_of(object_id) == Some(object_id)
}

pub fn is_copy(object_id: &str, key: &str) -> bool {
    is_listing(key) && object_id != key && key_of(object_id) == Some(key)
}

pub fn listed(db: &Db, key: &str) -> Option<Game> {
    cached(db)?.games.into_iter().find(|game| game.key == key)
}

pub fn console(db: &Db, object_id: &str) -> Option<String> {
    let key = key_of(object_id)?;
    let mut known = CONSOLES.lock().unwrap_or_else(|e| e.into_inner());
    let consoles = known.get_or_insert_with(|| {
        let games = cached(db).map(|cache| cache.games).unwrap_or_default();
        games.into_iter().map(|g| (g.key, g.console)).collect()
    });
    consoles.get(key).cloned()
}

pub fn consoles(games: &[Game]) -> Vec<String> {
    let mut consoles: Vec<String> = games.iter().map(|g| g.console.clone()).collect();
    consoles.sort_unstable();
    consoles.dedup();
    consoles.sort_by(|a, b| library::compare_titles(a, b));
    consoles
}

pub fn genres(games: &[Game]) -> Vec<String> {
    let mut genres: Vec<String> = games.iter().flat_map(|g| g.genres.clone()).collect();
    genres.sort();
    genres.dedup();
    genres
}

pub fn search(games: &[Game], query: &Query, skip: usize, take: usize) -> (Vec<Value>, u64) {
    let folded = library::search_key(query.title);
    let words: Vec<String> = folded
        .split_whitespace()
        .map(letters)
        .filter(|w| !w.is_empty())
        .collect();
    let any = |wanted: &[String], has: &dyn Fn(&String) -> bool| {
        wanted.is_empty() || wanted.iter().any(has)
    };
    let mut found: Vec<&Game> = games
        .iter()
        .filter(|g| any(query.consoles, &|c| *c == g.console))
        .filter(|g| any(query.genres, &|genre| g.genres.contains(genre)))
        .filter(|g| {
            let title = letters(&g.title);
            words.iter().all(|w| title.contains(w.as_str()))
        })
        .collect();
    found.sort_by(|a, b| {
        let titles = library::compare_titles(&a.title, &b.title);
        match query.sort {
            Sort::Popularity => b.stars.cmp(&a.stars).then(titles),
            Sort::TitleAsc => titles,
            Sort::TitleDesc => titles.reverse(),
        }
        .then_with(|| a.key.cmp(&b.key))
    });
    let count = found.len() as u64;
    let edges = found
        .into_iter()
        .skip(skip)
        .take(take)
        .map(|g| {
            json!({
                "shop": SHOP,
                "objectId": g.key,
                "title": g.title,
                "platform": g.console,
                "genres": g.genres,
                "libraryImageUrl": g.cover,
            })
        })
        .collect();
    (edges, count)
}

pub fn add(db: &Db, key: &str, title: &str, cover: Option<String>) -> Result<String, String> {
    let object_id = new_id(key);
    scan::add_custom_game_as(db, &object_id, title, None).map_err(|e| e.to_string())?;
    if cover.is_some() {
        artwork::update_custom_asset(
            db,
            SHOP,
            &object_id,
            &AssetChange {
                asset_type: "grid",
                url: cover,
                original: None,
                artwork_id: None,
            },
        );
    }
    Ok(object_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const NAMES: [&str; 3] = ["Nintendo Switch", "Nintendo Switch 2", "Wii"];

    fn project(title: &str, console: &str, stars: u64) -> Project {
        Project {
            title: Some(title.into()),
            console: Some(console.into()),
            genres: Some(vec!["Action".into()]),
            boxart_url: None,
            stars: Some(stars),
        }
    }

    fn sample() -> Vec<Game> {
        games(vec![
            project("Monster Hunter Rise", NAMES[0], 5),
            project(
                "Monster Hunter Generations Ultimate (MHGU Recomp)",
                NAMES[0],
                9,
            ),
            project("Monster Hunter Generations Ultimate", NAMES[0], 1),
            project("Pokémon Violet (A)", NAMES[0], 3),
            project("Pokemon Violet", NAMES[0], 1),
            project("Mario Kart World", NAMES[1], 2),
            project("Mario Kart Wii", NAMES[2], 4),
        ])
    }

    fn titles(query: Query) -> Vec<String> {
        search(&sample(), &query, 0, 30)
            .0
            .iter()
            .map(|g| g["title"].as_str().unwrap().to_string())
            .collect()
    }

    const ALL: Query = Query {
        title: "",
        consoles: &[],
        genres: &[],
        sort: Sort::Popularity,
    };

    #[test]
    fn projects_of_one_game_are_one_entry() {
        let games = sample();
        assert_eq!(games.len(), 5);
        assert_eq!(consoles(&games), NAMES);
        assert_eq!(games[0].title, "Monster Hunter Generations Ultimate");
        assert_eq!(games[0].stars, 10);
        assert!(
            games
                .iter()
                .any(|g| g.title == "Pokémon Violet" && g.stars == 4)
        );
    }

    #[test]
    fn the_project_name_is_cut_from_a_title() {
        assert_eq!(game_title("ARMS (arms-vr)"), "ARMS");
        assert_eq!(game_title("Ys (a (b) c)"), "Ys");
        assert_eq!(game_title("Ys (a) Origin"), "Ys (a) Origin");
        assert_eq!(game_title("(x)"), "(x)");
        assert_eq!(game_title("SSX (2012)"), "SSX (2012)");
        assert_eq!(
            game_title("Super Mario Bros. 2 (Japan)"),
            "Super Mario Bros. 2 (Japan)"
        );
        assert_eq!(game_title("Ys x)"), "Ys x)");
    }

    #[test]
    fn search_filters_and_sorts() {
        assert_eq!(
            titles(Query {
                title: "monster ultimate",
                ..ALL
            }),
            ["Monster Hunter Generations Ultimate"]
        );
        assert_eq!(
            titles(Query {
                title: "pokemon",
                ..ALL
            }),
            ["Pokémon Violet"]
        );
        let second = [NAMES[1].to_string()];
        assert_eq!(
            titles(Query {
                consoles: &second,
                ..ALL
            }),
            ["Mario Kart World"]
        );
        assert_eq!(
            titles(Query {
                sort: Sort::TitleDesc,
                ..ALL
            })[0],
            "Pokémon Violet"
        );
        assert_eq!(search(&sample(), &ALL, 3, 30).0.len(), 2);
        assert_eq!(search(&sample(), &ALL, 3, 30).1, 5);
    }

    #[test]
    fn a_library_game_finds_its_console() {
        let db = crate::steam_import::temp_db("decomp-console");
        let games = sample();
        let id = new_id(&games[0].key);
        assert_eq!(console(&db, &id), None);
        keep(&db, games);
        assert_eq!(console(&db, &id).as_deref(), Some(NAMES[0]));
        assert_eq!(console(&db, &sample()[0].key).as_deref(), Some(NAMES[0]));
        assert_eq!(listed(&db, &sample()[0].key), Some(sample()[0].clone()));
        assert_eq!(listed(&db, "dec0de50-1234-8123-8123"), None);
        assert_eq!(console(&db, &new_id("dec0de50-1234-8123-8123")), None);
        assert_eq!(console(&db, &uuid::Uuid::new_v4().to_string()), None);
        keep(&db, Vec::new());
        assert_eq!(console(&db, &id), None);
    }

    proptest! {
        #[test]
        fn every_project_of_a_game_has_its_key(name in "[a-zA-Z0-9 :'-]{0,30}[a-z]", project in "[a-z -]{0,20}") {
            let title = format!("{name} ({project})");
            prop_assert_eq!(
                key_for(NAMES[0], game_title(&title)),
                key_for(NAMES[0], game_title(&name))
            );
        }

        #[test]
        fn an_added_game_keeps_its_catalogue_key(title in ".{1,40}", second: bool) {
            let key = key_for(NAMES[usize::from(second)], &title);
            let id = new_id(&key);
            prop_assert!(uuid::Uuid::parse_str(&id).is_ok());
            prop_assert_eq!(key_of(&id), Some(key.as_str()));
            prop_assert_ne!(new_id(&key), id.clone());
            prop_assert_eq!(key_of(&key), Some(key.as_str()));
            prop_assert!(is_listing(&key) && !is_listing(&id));
            prop_assert!(is_copy(&id, &key));
            prop_assert!(!is_copy(&key, &key) && !is_copy(&id, &id));
            prop_assert!(!is_copy(&new_id("dec0de50-1234-8123-8123"), &key));
        }

        #[test]
        fn other_custom_games_are_not_decomp(bytes: [u8; 16]) {
            let id = uuid::Builder::from_random_bytes(bytes).into_uuid().to_string();
            prop_assert_eq!(key_of(&id), None);
            prop_assert_eq!(key_of(&id[..KEY_LEN]), None);
            prop_assert!(!is_listing(&id) && !is_listing(&id[..KEY_LEN]));
        }
    }
}

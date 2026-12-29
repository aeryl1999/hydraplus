use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use hydra_db::{Db, keys};
use serde_json::{Map, Value, json};

use crate::steam_import;

type Obj = Map<String, Value>;

pub const SYNCED_AT: &str = "steamPlaytimeLastSyncedAt";
const PLAYTIME: &str = "steamPlayTimeInMilliseconds";
const MAX_DEPTH: usize = 64;
const REREADS: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(20)];

#[derive(Clone, Debug, PartialEq)]
pub enum Vdf {
    Text(String),
    Block(Vec<(String, Vdf)>),
}

impl Vdf {
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Block(pairs) => pairs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            Vdf::Text(_) => None,
        }
    }

    pub fn at(&self, path: &[&str]) -> Option<&Vdf> {
        path.iter().try_fold(self, |node, key| node.get(key))
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Vdf::Text(text) => Some(text),
            Vdf::Block(_) => None,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Token {
    Text(String),
    Open,
    Close,
}

fn tokens(input: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            '{' => {
                chars.next();
                out.push(Token::Open);
            }
            '}' => {
                chars.next();
                out.push(Token::Close);
            }
            '/' => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    for c in chars.by_ref() {
                        if c == '\n' {
                            break;
                        }
                    }
                } else {
                    let mut word = String::from('/');
                    word.extend(chars.by_ref().take_while(|c| !c.is_whitespace()));
                    out.push(Token::Text(word));
                }
            }
            '[' => {
                for c in chars.by_ref() {
                    if c == ']' {
                        break;
                    }
                }
            }
            '"' => {
                chars.next();
                let mut text = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '"' => break,
                        '\\' => match chars.next() {
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some(other) => text.push(other),
                            None => break,
                        },
                        other => text.push(other),
                    }
                }
                out.push(Token::Text(text));
            }
            _ => {
                let mut word = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() || matches!(c, '{' | '}' | '"') {
                        break;
                    }
                    word.push(c);
                    chars.next();
                }
                out.push(Token::Text(word));
            }
        }
    }
    out
}

pub fn parse_text_vdf(input: &str) -> Option<Vdf> {
    let tokens = tokens(input);
    let mut at = 0;
    let root = block(&tokens, &mut at, 0)?;
    (at == tokens.len()).then_some(root)
}

fn block(tokens: &[Token], at: &mut usize, depth: usize) -> Option<Vdf> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut pairs = Vec::new();
    loop {
        match tokens.get(*at) {
            None => return (depth == 0).then_some(Vdf::Block(pairs)),
            Some(Token::Close) => {
                if depth == 0 {
                    return None;
                }
                *at += 1;
                return Some(Vdf::Block(pairs));
            }
            Some(Token::Open) => return None,
            Some(Token::Text(key)) => {
                *at += 1;
                let value = match tokens.get(*at)? {
                    Token::Text(value) => {
                        *at += 1;
                        Vdf::Text(value.clone())
                    }
                    Token::Open => {
                        *at += 1;
                        block(tokens, at, depth + 1)?
                    }
                    Token::Close => return None,
                };
                pairs.push((key.clone(), value));
            }
        }
    }
}

pub fn minutes_in(localconfig: &Vdf) -> HashMap<String, u64> {
    let Some(Vdf::Block(apps)) =
        localconfig.at(&["UserLocalConfigStore", "Software", "Valve", "Steam", "apps"])
    else {
        return HashMap::new();
    };
    apps.iter()
        .filter(|(id, _)| steam_apps_id(id))
        .filter_map(|(id, app)| {
            let minutes = app.get("Playtime")?.text()?.trim().parse::<u64>().ok()?;
            (minutes > 0).then(|| (id.clone(), minutes))
        })
        .collect()
}

fn steam_apps_id(id: &str) -> bool {
    crate::steam_apps::is_valid_app_id(id)
}

pub fn minutes_by_app(steam: &Path) -> HashMap<String, u64> {
    let mut minutes: HashMap<String, u64> = HashMap::new();
    for user in crate::steam_shortcuts::user_ids(steam) {
        let path = steam
            .join("userdata")
            .join(&user)
            .join("config")
            .join("localconfig.vdf");
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Some(vdf) = parse_text_vdf(&String::from_utf8_lossy(&bytes)) else {
            log::warn!(target: "steam-playtime", "{} isn't a text VDF", path.display());
            continue;
        };
        for (app, played) in minutes_in(&vdf) {
            let best = minutes.entry(app).or_default();
            *best = (*best).max(played);
        }
    }
    minutes
}

fn flag(game: &Obj, key: &str) -> bool {
    game.get(key).and_then(Value::as_bool) == Some(true)
}

pub fn is_local_managed(game: &Obj) -> bool {
    steam_import::is_marked(game)
        && !flag(game, "hasActiveSteamImport")
        && (is_stamped(game) || !steam_import::hydra_counted(game))
}

fn is_stamped(game: &Obj) -> bool {
    game.get(SYNCED_AT).is_some_and(|v| !v.is_null())
}

pub fn apply(db: &Db, minutes: &HashMap<String, u64>) -> usize {
    let games = db.entries::<Obj>(keys::GAMES).unwrap_or_default();
    let mut changed = 0;
    for (key, game) in games {
        if !is_local_managed(&game) {
            continue;
        }
        let Some(played) = game
            .get("objectId")
            .and_then(Value::as_str)
            .and_then(|id| minutes.get(id))
        else {
            continue;
        };
        let millis = (*played as f64) * 60_000.0;
        let current = game.get(PLAYTIME).and_then(Value::as_f64).unwrap_or(0.0);
        if current == millis && is_stamped(&game) {
            continue;
        }
        let written = crate::library_actions::update_game_record(db, &key, |game| {
            if !is_local_managed(game) {
                return;
            }
            game.insert(PLAYTIME.into(), json!(millis));
            game.insert(SYNCED_AT.into(), json!(crate::library_actions::now_iso()));
        });
        if matches!(written, Ok(Some(_))) {
            changed += 1;
        }
    }
    changed
}

pub fn apply_detected(db: &Db) -> usize {
    let Some(steam) = crate::steam_apps::steam_location() else {
        return 0;
    };
    let minutes = minutes_by_app(&steam);
    if minutes.is_empty() {
        return 0;
    }
    apply(db, &minutes)
}

pub fn keep_local(local: &Obj, remote: &Value, steam: f64) -> f64 {
    let imported = remote.get("hasActiveSteamImport").and_then(Value::as_bool) == Some(true);
    if imported || !is_local_managed(local) || !is_stamped(local) {
        return steam;
    }
    let local_steam = local.get(PLAYTIME).and_then(Value::as_f64).unwrap_or(0.0);
    steam.max(local_steam)
}

pub fn counts_hydra_playtime(
    count: bool,
    game: &Obj,
    is_steam_library_path: bool,
    enable_hydra_playtime_tracking: bool,
) -> bool {
    if is_local_managed(game) && is_steam_library_path && !enable_hydra_playtime_tracking {
        false
    } else {
        count
    }
}

type Listener = Arc<dyn Fn() + Send + Sync>;
static DB: OnceLock<Arc<Db>> = OnceLock::new();
static LISTENER: OnceLock<Listener> = OnceLock::new();
static REREADING: Mutex<(bool, bool)> = Mutex::new((false, false));

pub fn install(db: Arc<Db>, on_change: impl Fn() + Send + Sync + 'static) {
    let _ = DB.set(db);
    let _ = LISTENER.set(Arc::new(on_change));
}

fn notify(changed: usize) {
    if changed > 0
        && let Some(listener) = LISTENER.get()
    {
        listener();
    }
}

pub fn refresh() -> usize {
    let Some(db) = DB.get() else {
        return 0;
    };
    let changed = apply_detected(db);
    notify(changed);
    changed
}

pub fn on_game_closed(game: &Obj) {
    if !is_local_managed(game) || crate::test_mode::skip("Steam local playtime re-read") {
        return;
    }
    {
        let mut state = REREADING.lock().unwrap_or_else(|e| e.into_inner());
        if state.0 {
            state.1 = true;
            return;
        }
        *state = (true, false);
    }
    let spawned = std::thread::Builder::new()
        .name("steam-local-playtime".into())
        .spawn(|| {
            loop {
                for wait in REREADS {
                    std::thread::sleep(wait);
                    refresh();
                }
                let mut state = REREADING.lock().unwrap_or_else(|e| e.into_inner());
                if !std::mem::take(&mut state.1) {
                    state.0 = false;
                    break;
                }
            }
        });
    if let Err(error) = spawned {
        *REREADING.lock().unwrap_or_else(|e| e.into_inner()) = (false, false);
        log::warn!(target: "steam-playtime", "re-read: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCALCONFIG: &str = r#"
"UserLocalConfigStore"
{
	// a comment
	"software"
	{
		"Valve"
		{
			"Steam"
			{
				"apps"
				{
					"620"
					{
						"LastPlayed"		"1700000000"
						"Playtime2wks"		"999"
						"Playtime"		"125"
						"cloud"
						{
							"last_sync_state"		"synchronized"
						}
					}
					"570"
					{
						"playtime"		"0"
					}
					"440"
					{
						"Playtime"		"abc"
					}
					"730"
					{
						"Playtime"		"30"
					}
				}
			}
		}
	}
	"friends" { "name" "He said \"hi\"\\" [$WIN32] }
}
"#;

    #[test]
    fn a_text_vdf_parses_with_comments_escapes_and_any_case() {
        let vdf = parse_text_vdf(LOCALCONFIG).expect("vdf");
        assert_eq!(
            vdf.at(&["userlocalconfigstore", "friends", "name"])
                .and_then(Vdf::text),
            Some("He said \"hi\"\\")
        );
        let minutes = minutes_in(&vdf);
        assert_eq!(minutes.get("620"), Some(&125), "not Playtime2wks");
        assert_eq!(minutes.get("730"), Some(&30));
        assert!(!minutes.contains_key("570") && !minutes.contains_key("440"));
        assert_eq!(parse_text_vdf("\"a\" { \"b\" \"c\""), None);
        assert_eq!(parse_text_vdf("\"a\" }"), None);
        let deep = "\"k\" {".repeat(MAX_DEPTH + 2) + &"}".repeat(MAX_DEPTH + 2);
        assert_eq!(parse_text_vdf(&deep), None);
    }

    #[test]
    fn every_steam_account_here_is_read_and_the_most_wins() {
        let dir = std::env::temp_dir().join(format!(
            "hydra-steam-local-playtime-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        for (user, played) in [("111", "125"), ("222", "300")] {
            let config = dir.join("userdata").join(user).join("config");
            std::fs::create_dir_all(&config).unwrap();
            let mut text = LOCALCONFIG.replace("\"125\"", &format!("\"{played}\""));
            if user == "222" {
                text = text.replace("\"30\"", "\"5\"");
            }
            let mut bytes = text.into_bytes();
            bytes.extend_from_slice(b"\n// \xff\xfe\n");
            std::fs::write(config.join("localconfig.vdf"), bytes).unwrap();
        }
        let minutes = minutes_by_app(&dir);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(minutes.get("620"), Some(&300));
        assert_eq!(minutes.get("730"), Some(&30));
    }

    fn game(object_id: &str, marked: bool, imported: bool) -> Obj {
        json!({
            "shop": "steam", "objectId": object_id, "title": "t",
            "launchThroughSteam": marked, "hasActiveSteamImport": imported,
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn only_marked_games_without_an_import_take_steams_count() {
        let db = steam_import::temp_db("playtime");
        db.put_in(keys::GAMES, "steam:620", &game("620", true, false))
            .unwrap();
        db.put_in(keys::GAMES, "steam:730", &game("730", false, false))
            .unwrap();
        db.put_in(keys::GAMES, "steam:440", &game("440", true, true))
            .unwrap();
        let minutes: HashMap<String, u64> = [("620", 125), ("730", 30), ("440", 10)]
            .into_iter()
            .map(|(id, m)| (id.to_string(), m))
            .collect();
        assert_eq!(apply(&db, &minutes), 1);
        let read = |key: &str| db.get_in::<Obj>(keys::GAMES, key).unwrap();
        assert_eq!(read("steam:620")[PLAYTIME], json!(125.0 * 60_000.0));
        assert!(read("steam:620")[SYNCED_AT].is_string());
        assert!(read("steam:730").get(PLAYTIME).is_none());
        assert!(read("steam:440").get(PLAYTIME).is_none());
        assert_eq!(apply(&db, &minutes), 0);
    }

    #[test]
    fn a_merge_keeps_the_local_count_until_the_account_imports() {
        let mut local = game("620", true, false);
        local.insert(PLAYTIME.into(), json!(7_500_000.0));
        assert_eq!(keep_local(&local, &json!({}), 0.0), 0.0);
        local.insert(SYNCED_AT.into(), json!("2026-01-01T00:00:00.000Z"));
        assert_eq!(keep_local(&local, &json!({}), 0.0), 7_500_000.0);
        assert_eq!(keep_local(&local, &json!({}), 9e6), 9e6);
        let imported = json!({ "hasActiveSteamImport": true });
        assert_eq!(keep_local(&local, &imported, 0.0), 0.0);
        let unmarked = game("620", false, false);
        assert_eq!(keep_local(&unmarked, &json!({}), 0.0), 0.0);
        let (_, steam, _) = crate::library_actions::merge_play_time(&local, &json!({}));
        assert_eq!(steam, 7_500_000.0);
    }

    #[test]
    fn hydra_stops_counting_only_a_local_managed_game_run_from_steam() {
        let marked = game("620", true, false);
        assert!(!counts_hydra_playtime(true, &marked, true, false));
        assert!(counts_hydra_playtime(true, &marked, true, true));
        assert!(counts_hydra_playtime(true, &marked, false, false));
        let scanned = game("620", false, false);
        assert!(counts_hydra_playtime(true, &scanned, true, false));
        let imported = game("620", true, true);
        assert!(!counts_hydra_playtime(false, &imported, true, false));
    }

    #[test]
    fn hours_hydra_already_counted_never_show_twice() {
        let db = steam_import::temp_db("counted");
        let mut counted = game("620", true, false);
        counted.insert("playTimeInMilliseconds".into(), json!(3_600_000));
        db.put_in(keys::GAMES, "steam:620", &counted).unwrap();
        let minutes = HashMap::from([("620".to_string(), 60)]);
        assert_eq!(apply(&db, &minutes), 0);
        let stored = db.get_in::<Obj>(keys::GAMES, "steam:620").unwrap();
        assert!(stored.get(PLAYTIME).is_none());
        assert!(counts_hydra_playtime(true, &stored, true, false));
    }

    proptest::proptest! {
        #[test]
        fn a_damaged_vdf_never_panics(
            bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..400),
            marks in "[\"{}/\\\\\\[\\] a\n]{0,200}",
            cut in 0..LOCALCONFIG.len(),
        ) {
            for input in [
                String::from_utf8_lossy(&bytes).into_owned(),
                marks,
                String::from_utf8_lossy(&LOCALCONFIG.as_bytes()[..cut]).into_owned(),
            ] {
                if let Some(vdf) = parse_text_vdf(&input) {
                    minutes_in(&vdf);
                }
            }
        }

        #[test]
        fn one_count_per_session(
            hydra in 0u32..1000, steam in 1u64..1000, imported: bool, count: bool,
        ) {
            let db = steam_import::temp_db("session");
            let mut record = game("620", true, imported);
            record.insert("playTimeInMilliseconds".into(), json!(hydra));
            db.put_in(keys::GAMES, "steam:620", &record).unwrap();
            apply(&db, &HashMap::from([("620".to_string(), steam)]));
            let stored = db.get_in::<Obj>(keys::GAMES, "steam:620").unwrap();
            let steam_counts = stored.get(PLAYTIME).is_some();
            let hydra_counts = counts_hydra_playtime(count, &stored, true, false);
            proptest::prop_assert!(!(steam_counts && hydra_counts));
            proptest::prop_assert!(!(steam_counts && hydra > 0));
        }
    }
}

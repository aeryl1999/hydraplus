use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use hydra_db::{Db, keys};
use serde_json::{Map, Value, json};

use crate::api::HydraApi;
use crate::executables::{self, Scope};
use crate::scan::FoundGame;
use crate::steam_link::SteamPaths;
use crate::{library_actions, scan, steam_apps};

type Obj = Map<String, Value>;

pub const MARKER: &str = "launchThroughSteam";

fn text<'a>(game: &'a Obj, key: &str) -> Option<&'a str> {
    game.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn flag(game: &Obj, key: &str) -> bool {
    game.get(key).and_then(Value::as_bool) == Some(true)
}

pub fn is_marked(game: &Obj) -> bool {
    text(game, "shop") == Some("steam") && flag(game, MARKER) && !flag(game, "isDeleted")
}

pub fn launches_through_steam(game: &Obj) -> bool {
    is_marked(game)
        && text(game, "executablePath").is_none()
        && text(game, "objectId").is_some_and(steam_apps::is_valid_app_id)
}

pub fn row_loses_marker(
    game: &Obj,
    executable_gone: bool,
    libraries: &mut Option<Vec<PathBuf>>,
) -> bool {
    if !is_marked(game) {
        return false;
    }
    if executable_gone {
        return true;
    }
    if text(game, "executablePath").is_some() {
        return false;
    }
    let libraries = libraries.get_or_insert_with(|| {
        steam_apps::steam_location()
            .map(|steam| steam_apps::library_folders(&steam))
            .unwrap_or_default()
    });
    let installed = text(game, "objectId").is_some_and(|id| {
        steam_apps::app_install_directories(&HashSet::from([id.to_string()]), libraries)
            .contains_key(id)
    });
    if installed {
        return false;
    }
    let has = |library: &PathBuf| library.join("steamapps").is_dir();
    if !libraries.first().is_some_and(has) {
        return true;
    }
    libraries.iter().skip(1).all(has)
}

pub(crate) fn hydra_counted(game: &Obj) -> bool {
    game.get("playTimeInMilliseconds")
        .and_then(Value::as_f64)
        .is_some_and(|t| t > 0.0)
}

fn stale_executable(game: &Obj, libraries: &[PathBuf]) -> bool {
    is_marked(game)
        && text(game, "executablePath").is_some_and(|path| scan::executable_gone(path, libraries))
}

fn clear_executable(db: &Db, key: &str) {
    let _ = library_actions::update_game_record(db, key, |game| {
        game.remove("executablePath");
        game.remove("executablePathUpdatedAt");
    });
}

pub fn launch_url(game: &Obj) -> Option<String> {
    launches_through_steam(game)
        .then(|| text(game, "objectId"))
        .flatten()
        .map(|id| format!("steam://rungameid/{id}"))
}

pub fn is_known_tool(name: &str) -> bool {
    let name = name.trim().to_lowercase();
    name.contains("steamworks common redistributables")
        || name == "proton"
        || name.starts_with("proton ")
        || name.contains("steam linux runtime")
}

pub trait Resolve {
    fn executable(&self, app_id: &str, install_directory: &Path) -> Option<PathBuf>;
    fn kind(&self, app_id: &str) -> Option<String>;
}

pub struct SteamResolver {
    infos: HashMap<String, steam_apps::AppInfo>,
}

impl SteamResolver {
    pub fn new(paths: &SteamPaths, app_ids: HashSet<String>) -> Self {
        let infos = paths
            .steam
            .as_ref()
            .filter(|_| !app_ids.is_empty())
            .map(|steam| {
                steam_apps::read_steam_app_info(steam, &app_ids).unwrap_or_else(|error| {
                    log::warn!(
                        target: "steam-import",
                        "Failed to read Steam app info from {} {error}",
                        steam.display()
                    );
                    HashMap::new()
                })
            })
            .unwrap_or_default();
        Self { infos }
    }
}

impl Resolve for SteamResolver {
    fn executable(&self, app_id: &str, install_directory: &Path) -> Option<PathBuf> {
        if let Some(found) = self
            .infos
            .get(app_id)
            .and_then(|info| steam_apps::resolve_executable(info, install_directory))
        {
            return Some(found);
        }
        let known = executables::for_game("steam", app_id)?;
        executables::find_in_folder(install_directory, &known, Scope::Installation, None)
    }

    fn kind(&self, app_id: &str) -> Option<String> {
        self.infos.get(app_id).and_then(|info| info.kind.clone())
    }
}

fn found(game: &Obj, object_id: &str, executable: &str) -> FoundGame {
    FoundGame {
        title: text(game, "title").unwrap_or_default().to_string(),
        executable_path: executable.to_string(),
        icon_url: text(game, "iconUrl").map(str::to_string),
        shop: "steam".into(),
        object_id: object_id.to_string(),
    }
}

fn mark_and_link(db: &Db, key: &str, executable: Option<&str>, mark: bool) -> Option<Obj> {
    let mut changed = false;
    let record = library_actions::update_game_record(db, key, |game| {
        if mark && !flag(game, MARKER) {
            game.insert(MARKER.into(), json!(true));
            changed = true;
        }
        if let Some(executable) = executable
            && text(game, "executablePath").is_none()
        {
            game.insert("executablePath".into(), json!(executable));
            game.insert(
                "executablePathUpdatedAt".into(),
                json!(library_actions::now_iso()),
            );
            changed = true;
        }
    })
    .ok()
    .flatten()?;
    changed.then_some(record)
}

#[derive(Debug, Default)]
pub struct Linked {
    pub linked: Vec<FoundGame>,
    pub unresolved: usize,
}

pub fn link_launch_through_steam(db: &Db, libraries: &[PathBuf], resolve: &dyn Resolve) -> Linked {
    let mut result = Linked::default();
    let candidates: Vec<(String, Obj)> = db
        .entries::<Obj>(keys::GAMES)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, game)| {
            (launches_through_steam(game) || stale_executable(game, libraries))
                && !flag(game, "hasActiveSteamImport")
        })
        .collect();
    for (key, game) in candidates {
        if text(&game, "executablePath").is_some() {
            clear_executable(db, &key);
        }
        let object_id = text(&game, "objectId").unwrap_or_default().to_string();
        let executable = steam_apps::find_installed_app(&object_id, libraries)
            .and_then(|app| resolve.executable(&object_id, &app.install_directory));
        let Some(executable) = executable else {
            result.unresolved += 1;
            continue;
        };
        let executable = executable.to_string_lossy().into_owned();
        if mark_and_link(db, &key, Some(&executable), true).is_some() {
            log::info!(target: "steam-import", "Linked {object_id} (launchThroughSteam): {executable}");
            result.linked.push(found(&game, &object_id, &executable));
        }
    }
    if result.unresolved > 0 {
        log::info!(
            target: "steam-import",
            "{} launchThroughSteam games keep playing through steam://",
            result.unresolved
        );
    }
    result
}

#[derive(Debug, Default)]
pub struct Imported {
    pub added: Vec<FoundGame>,
    pub linked: Vec<FoundGame>,
    pub total: usize,
    pub failed: usize,
}

pub fn import_installed(
    db: &Db,
    api: &HydraApi,
    libraries: &[PathBuf],
    resolve: &dyn Resolve,
) -> Imported {
    let mut result = Imported::default();
    let apps: Vec<steam_apps::InstalledApp> = steam_apps::installed_apps(libraries)
        .into_iter()
        .filter(|app| match resolve.kind(&app.app_id) {
            Some(kind) => kind.eq_ignore_ascii_case("game"),
            None => !app.name.as_deref().is_some_and(is_known_tool),
        })
        .collect();
    result.total = apps.len();
    for app in apps {
        let object_id = app.app_id.as_str();
        let key = keys::game("steam", object_id);
        let executable = resolve
            .executable(object_id, &app.install_directory)
            .map(|p| p.to_string_lossy().into_owned());
        let existing: Option<Obj> = db.get_in(keys::GAMES, &key);
        match existing {
            Some(game) if !flag(&game, "isDeleted") => {
                if flag(&game, "hasActiveSteamImport") {
                    continue;
                }
                if text(&game, "executablePath").is_some() {
                    if !stale_executable(&game, libraries) {
                        continue;
                    }
                    clear_executable(db, &key);
                }
                let mark = executable.is_none() || !hydra_counted(&game);
                if let Some(record) = mark_and_link(db, &key, executable.as_deref(), mark) {
                    let path = text(&record, "executablePath").unwrap_or_default();
                    result.linked.push(found(&record, object_id, path));
                }
            }
            _ => {
                let Some(added) = scan::add_outside_library(
                    db,
                    api,
                    object_id,
                    executable.as_deref().unwrap_or(""),
                ) else {
                    result.failed += 1;
                    continue;
                };
                let _ = library_actions::update_game_record(db, &key, |game| {
                    if executable.is_none() || !hydra_counted(game) {
                        game.insert(MARKER.into(), json!(true));
                    }
                    if executable.is_none() {
                        game.remove("executablePath");
                        game.remove("executablePathUpdatedAt");
                    }
                });
                result.added.push(added);
            }
        }
    }
    log::info!(
        target: "steam-import",
        "Steam import: {} added, {} linked, {} failed, of {} installed",
        result.added.len(),
        result.linked.len(),
        result.failed,
        result.total
    );
    result
}

pub fn import_detected(db: &Db, api: &HydraApi) -> Imported {
    let paths = SteamPaths::detect();
    let apps = steam_apps::installed_apps(&paths.libraries);
    let ids: HashSet<String> = apps.iter().map(|app| app.app_id.clone()).collect();
    while executables::is_waiting_for_library(api) {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let wanted: Vec<&str> = apps
        .iter()
        .filter(|app| !app.name.as_deref().is_some_and(is_known_tool))
        .filter(|app| {
            let record: Option<Obj> = db.get_in(keys::GAMES, &keys::game("steam", &app.app_id));
            record.is_none_or(|game| {
                flag(&game, "isDeleted") || text(&game, "executablePath").is_none()
            })
        })
        .map(|app| app.app_id.as_str())
        .collect();
    executables::ensure_games(api, wanted, false);
    let resolver = SteamResolver::new(&paths, ids);
    let mut imported = import_installed(db, api, &paths.libraries, &resolver);
    let linked = link_launch_through_steam(db, &paths.libraries, &resolver);
    imported.linked.extend(linked.linked);
    imported
}

pub fn link_detected(db: &Db, api: &HydraApi) -> Linked {
    let paths = SteamPaths::detect();
    let ids: HashSet<String> = db
        .entries::<Obj>(keys::GAMES)
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, game)| launches_through_steam(game))
        .filter_map(|(_, game)| text(&game, "objectId").map(str::to_string))
        .collect();
    if ids.is_empty() || paths.libraries.is_empty() {
        return Linked::default();
    }
    let resolver = SteamResolver::new(&paths, ids.clone());
    let mut linked = link_launch_through_steam(db, &paths.libraries, &resolver);
    if linked.unresolved == 0 {
        return linked;
    }
    while executables::is_waiting_for_library(api) {
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    executables::ensure_games(api, ids.iter().map(String::as_str), false);
    let again = link_launch_through_steam(db, &paths.libraries, &resolver);
    linked.linked.extend(again.linked);
    linked.unresolved = again.unresolved;
    linked
}

#[cfg(test)]
pub(crate) fn temp_db(name: &str) -> std::sync::Arc<Db> {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let folder = std::env::temp_dir().join(format!(
        "hydra-steam-{name}-db-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::sync::Arc::new(Db::open(&folder).unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        kinds: HashMap<String, String>,
    }

    impl Resolve for Fixture {
        fn executable(&self, _: &str, install_directory: &Path) -> Option<PathBuf> {
            let exe = install_directory.join("game.exe");
            exe.is_file().then_some(exe)
        }
        fn kind(&self, app_id: &str) -> Option<String> {
            self.kinds.get(app_id).cloned()
        }
    }

    fn fixture() -> Fixture {
        Fixture {
            kinds: HashMap::new(),
        }
    }

    fn library(apps: &[(&str, &str, &str, u32, bool)]) -> (Cleanup, PathBuf) {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hydra-steam-import-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        let library = dir.join("lib");
        let steamapps = library.join("steamapps");
        std::fs::create_dir_all(steamapps.join("common")).unwrap();
        for (id, name, folder, flags, exe) in apps {
            std::fs::write(
                steamapps.join(format!("appmanifest_{id}.acf")),
                format!(
                    "\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n\t\"name\"\t\t\"{name}\"\n\t\"StateFlags\"\t\t\"{flags}\"\n\t\"installdir\"\t\t\"{folder}\"\n}}\n"
                ),
            )
            .unwrap();
            let install = steamapps.join("common").join(folder);
            std::fs::create_dir_all(&install).unwrap();
            if *exe {
                std::fs::write(install.join("game.exe"), b"").unwrap();
            }
        }
        (Cleanup(dir), library)
    }

    struct Cleanup(PathBuf);

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn db() -> std::sync::Arc<Db> {
        temp_db("import")
    }

    fn api(db: &std::sync::Arc<Db>) -> HydraApi {
        let _ = rustls::crypto::ring::default_provider().install_default();
        HydraApi::new(db.clone(), reqwest::blocking::Client::new())
    }

    fn put(db: &Db, id: &str, game: Value) {
        db.put_in(keys::GAMES, &keys::game("steam", id), &game)
            .unwrap();
    }

    fn get(db: &Db, id: &str) -> Obj {
        db.get_in(keys::GAMES, &keys::game("steam", id)).unwrap()
    }

    #[test]
    fn a_v4_game_gets_its_executable_and_one_without_keeps_playing_through_steam() {
        let (_l, lib) = library(&[
            ("10", "Linked", "linked", 4, true),
            ("20", "No exe", "noexe", 4, false),
            ("30", "User exe", "user", 4, true),
            ("40", "Deleted", "deleted", 4, true),
            ("50", "Imported", "imported", 4, true),
        ]);
        let db = db();
        let v4 = |extra: Value| {
            let mut game = json!({ "shop": "steam", "launchThroughSteam": true, "isDeleted": false, "title": "t" });
            game.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            game
        };
        put(&db, "10", v4(json!({ "objectId": "10" })));
        put(&db, "20", v4(json!({ "objectId": "20" })));
        put(
            &db,
            "30",
            v4(json!({ "objectId": "30", "executablePath": "/mine.exe" })),
        );
        put(
            &db,
            "40",
            v4(json!({ "objectId": "40", "isDeleted": true })),
        );
        put(
            &db,
            "50",
            v4(json!({ "objectId": "50", "hasActiveSteamImport": true })),
        );
        let result = link_launch_through_steam(&db, std::slice::from_ref(&lib), &fixture());
        assert_eq!(result.linked.len(), 1);
        assert_eq!(result.unresolved, 1);
        let linked = get(&db, "10");
        assert!(
            text(&linked, "executablePath").is_some_and(|p| p.ends_with("game.exe")),
            "{linked:?}"
        );
        assert!(!launches_through_steam(&linked));
        let fallback = get(&db, "20");
        assert!(launches_through_steam(&fallback));
        assert_eq!(
            launch_url(&fallback).as_deref(),
            Some("steam://rungameid/20")
        );
        assert_eq!(text(&get(&db, "30"), "executablePath"), Some("/mine.exe"));
        assert!(text(&get(&db, "40"), "executablePath").is_none());
        assert!(text(&get(&db, "50"), "executablePath").is_none());
    }

    #[test]
    fn the_import_links_library_games_and_skips_tools_and_partial_installs() {
        let (_l, lib) = library(&[
            ("100", "Game", "game", 4, true),
            ("200", "No exe", "noexe", 4, false),
            ("300", "Mine", "mine", 4, true),
            ("400", "Updating", "upd", 2, true),
            ("1493710", "Proton Experimental", "proton", 4, false),
            ("500", "Typed tool", "tool", 4, false),
            ("600", "Account import", "account", 4, true),
            ("700", "Played", "played", 4, true),
            ("800", "Played, no exe", "playednoexe", 4, false),
        ]);
        let db = db();
        put(
            &db,
            "100",
            json!({ "shop": "steam", "objectId": "100", "isDeleted": false }),
        );
        put(
            &db,
            "200",
            json!({ "shop": "steam", "objectId": "200", "isDeleted": false }),
        );
        put(
            &db,
            "300",
            json!({ "shop": "steam", "objectId": "300", "isDeleted": false, "executablePath": "/x.exe" }),
        );
        put(
            &db,
            "600",
            json!({ "shop": "steam", "objectId": "600", "isDeleted": false, "hasActiveSteamImport": true }),
        );
        for id in ["700", "800"] {
            put(
                &db,
                id,
                json!({ "shop": "steam", "objectId": id, "isDeleted": false, "playTimeInMilliseconds": 3_600_000 }),
            );
        }
        let api = api(&db);
        let mut resolver = fixture();
        resolver.kinds.insert("500".into(), "tool".into());
        let result = import_installed(&db, &api, &[lib], &resolver);
        assert_eq!(result.total, 6, "{result:?}");
        assert_eq!(result.linked.len(), 4, "{result:?}");
        assert!(result.added.is_empty());
        let game = get(&db, "100");
        assert!(flag(&game, MARKER));
        assert!(text(&game, "executablePath").is_some());
        assert!(launches_through_steam(&get(&db, "200")));
        let mine = get(&db, "300");
        assert_eq!(text(&mine, "executablePath"), Some("/x.exe"));
        assert!(!flag(&mine, MARKER));
        let account = get(&db, "600");
        assert!(!flag(&account, MARKER));
        assert!(text(&account, "executablePath").is_none());
        let played = get(&db, "700");
        assert!(text(&played, "executablePath").is_some());
        assert!(!flag(&played, MARKER));
        assert!(launches_through_steam(&get(&db, "800")));
    }

    #[test]
    fn a_moved_game_is_linked_again_and_an_updating_one_stays_playable() {
        let (_l, lib) = library(&[
            ("91", "Moved", "moved-new", 4, true),
            ("92", "Updating", "updating", 1026, false),
        ]);
        let db = db();
        let stale = lib.join("steamapps/common/moved-old/game.exe");
        put(
            &db,
            "91",
            json!({ "shop": "steam", "objectId": "91", "launchThroughSteam": true, "executablePath": stale.to_string_lossy() }),
        );
        let linked = link_launch_through_steam(&db, std::slice::from_ref(&lib), &fixture());
        assert_eq!(linked.linked.len(), 1, "{linked:?}");
        let moved = get(&db, "91");
        assert!(text(&moved, "executablePath").is_some_and(|p| p.contains("moved-new")));
        let updating = json!({ "shop": "steam", "objectId": "92", "launchThroughSteam": true });
        assert!(!row_loses_marker(
            updating.as_object().unwrap(),
            false,
            &mut Some(vec![lib.clone()])
        ));
    }

    #[test]
    fn a_row_loses_the_marker_once_steam_cant_play_the_game() {
        let (_l, lib) = library(&[("70", "Installed", "installed", 4, false)]);
        let game = |v: Value| v.as_object().unwrap().clone();
        let marked =
            |id: &str| json!({ "shop": "steam", "objectId": id, "launchThroughSteam": true });
        let libraries = || Some(vec![lib.clone()]);
        assert!(!row_loses_marker(
            &game(marked("70")),
            false,
            &mut libraries()
        ));
        assert!(row_loses_marker(
            &game(marked("80")),
            false,
            &mut libraries()
        ));
        assert!(row_loses_marker(
            &game(marked("70")),
            false,
            &mut Some(Vec::new())
        ));
        let gone = || Some(vec![PathBuf::from("/nonexistent/hydra-steam-root")]);
        assert!(row_loses_marker(&game(marked("70")), false, &mut gone()));
        let offline = || {
            Some(vec![
                lib.clone(),
                PathBuf::from("/nonexistent/hydra-steam-lib"),
            ])
        };
        assert!(!row_loses_marker(
            &game(marked("80")),
            false,
            &mut offline()
        ));
        let mut linked = marked("70");
        linked["executablePath"] = json!("/gone/game.exe");
        assert!(row_loses_marker(
            &game(linked.clone()),
            true,
            &mut libraries()
        ));
        assert!(!row_loses_marker(&game(linked), false, &mut libraries()));
        assert!(!row_loses_marker(
            &game(json!({ "shop": "steam", "objectId": "80" })),
            true,
            &mut libraries()
        ));
    }

    #[test]
    fn known_tools_are_recognised_by_name() {
        assert!(is_known_tool("Proton 9.0"));
        assert!(is_known_tool("Proton"));
        assert!(is_known_tool("Steam Linux Runtime 3.0 (sniper)"));
        assert!(is_known_tool("Steamworks Common Redistributables"));
        assert!(!is_known_tool("Protonaut"));
        assert!(!is_known_tool("Portal 2"));
    }

    #[test]
    fn only_a_marked_game_without_an_executable_plays_through_steam() {
        let game = |v: Value| v.as_object().unwrap().clone();
        assert!(launches_through_steam(&game(
            json!({ "shop": "steam", "objectId": "70", "launchThroughSteam": true })
        )));
        for other in [
            json!({ "shop": "steam", "objectId": "70" }),
            json!({ "shop": "steam", "objectId": "70", "launchThroughSteam": true, "executablePath": "/a" }),
            json!({ "shop": "steam", "objectId": "70", "launchThroughSteam": true, "isDeleted": true }),
            json!({ "shop": "epic", "objectId": "70", "launchThroughSteam": true }),
            json!({ "shop": "steam", "objectId": "x;y", "launchThroughSteam": true }),
        ] {
            assert!(!launches_through_steam(&game(other.clone())), "{other}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]
        #[test]
        fn importing_twice_changes_nothing(
            games in proptest::collection::vec(
                (proptest::bool::ANY, proptest::bool::ANY, 0u32..3), 1..6)
        ) {
            let ids: Vec<String> = (0..games.len()).map(|i| (100 + i).to_string()).collect();
            let apps: Vec<_> = games
                .iter()
                .zip(&ids)
                .map(|((has_exe, _, _), id)| (id.as_str(), "Game", id.as_str(), 4, *has_exe))
                .collect();
            let (_l, lib) = library(&apps);
            let db = db();
            for ((_, picked, played), id) in games.iter().zip(&ids) {
                let mut game = json!({
                    "shop": "steam", "objectId": id, "isDeleted": false,
                    "playTimeInMilliseconds": played * 60_000,
                });
                if *picked {
                    game["executablePath"] = json!("/mine.exe");
                }
                put(&db, id, game);
            }
            let api = api(&db);
            let libraries = std::slice::from_ref(&lib);
            import_installed(&db, &api, libraries, &fixture());
            let first: Vec<Obj> = ids.iter().map(|id| get(&db, id)).collect();
            let again = import_installed(&db, &api, libraries, &fixture());
            proptest::prop_assert!(again.added.is_empty() && again.linked.is_empty());
            let second: Vec<Obj> = ids.iter().map(|id| get(&db, id)).collect();
            proptest::prop_assert_eq!(&first, &second);
            for ((has_exe, picked, played), game) in games.iter().zip(&second) {
                if *picked {
                    proptest::prop_assert_eq!(text(game, "executablePath"), Some("/mine.exe"));
                }
                if *played > 0 && (*picked || *has_exe) {
                    proptest::prop_assert!(!flag(game, MARKER));
                }
            }
        }
    }
}

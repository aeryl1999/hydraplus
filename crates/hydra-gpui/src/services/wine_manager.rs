use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::App;
use hydra_cloud_save::local::{self, Store};
use hydra_cloud_save::model::GameId;
use hydra_db::keys;
use hydra_launch::wine_manager::backup::{self, Backup, Summary};
use hydra_launch::wine_manager::library::{self, Game, Installed, Prefix};
use hydra_launch::wine_manager::prefix::{self, Target};
use hydra_launch::wine_manager::releases::{self, Release, Tool};
use hydra_launch::wine_manager::{install, launch, own_tools_dir};
use serde_json::{Map, Value, json};

use crate::app::{self, tr, tr_with};
use crate::services::hydra_toast as toast;
use crate::services::{epic_linux, games, prefs};
use crate::ui_thread;

const FRESH: Duration = Duration::from_secs(15 * 60);
const DEFAULT_PROTON: &str = "defaultProtonPath";

#[derive(Clone)]
pub struct Version {
    pub installed: Installed,
    pub size: u64,
    pub used_by: Vec<String>,
    pub used_titles: Vec<String>,
    pub is_default: bool,
    pub unused: bool,
    pub update: Option<Release>,
}

#[derive(Clone)]
pub struct PrefixRow {
    pub prefix: Prefix,
    pub size: u64,
}

#[derive(Clone)]
pub struct Deleted {
    pub path: PathBuf,
    pub titles: Vec<String>,
    pub backup: Backup,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub versions: Vec<Version>,
    pub prefixes: Vec<PrefixRow>,
    pub deleted: Vec<Deleted>,
    pub backups_bytes: u64,
    pub has_save_folder: bool,
    pub default_proton: Option<PathBuf>,
}

pub struct Download {
    pub release: Release,
    done: AtomicU64,
    cancel: AtomicBool,
}

impl Download {
    pub fn done(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }
}

#[derive(Clone)]
pub enum Action {
    Recreate,
    Delete,
    Move(PathBuf),
}

#[derive(Default)]
struct State {
    snapshot: Option<Arc<Snapshot>>,
    scanning: bool,
    rescan: bool,
    releases: HashMap<&'static str, (Instant, Arc<Vec<Release>>)>,
    loading: HashSet<&'static str>,
    downloads: HashMap<String, Arc<Download>>,
    busy: HashSet<PathBuf>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<T>(change: impl FnOnce(&mut State) -> T) -> T {
    let mut state: MutexGuard<Option<State>> = STATE.lock().unwrap_or_else(|e| e.into_inner());
    change(state.get_or_insert_with(State::default))
}

pub fn snapshot() -> Option<Arc<Snapshot>> {
    with(|state| state.snapshot.clone())
}

pub fn releases_of(tool: Tool) -> Option<Arc<Vec<Release>>> {
    with(|state| state.releases.get(tool.id()).map(|(_, list)| list.clone()))
}

pub fn is_loading(tool: Tool) -> bool {
    with(|state| state.loading.contains(tool.id()))
}

pub fn download_of(release: &Release) -> Option<Arc<Download>> {
    with(|state| state.downloads.get(&release.stem).cloned())
}

pub fn is_busy(prefix: &Path) -> bool {
    with(|state| state.busy.contains(prefix))
}

pub fn is_running(row: &Prefix) -> bool {
    row.games
        .iter()
        .any(|game| games::is_running_now(&game.key))
}

fn repaint() {
    ui_thread::invoke(|cx| cx.refresh_windows());
}

fn background(name: &str, work: impl FnOnce() + Send + 'static) {
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            hydra_cloud_save::lower_priority();
            work();
        });
    if let Err(error) = spawned {
        log::warn!(target: "wine-manager", "{name}: {error}");
    }
}

fn report(key: &'static str, error: String) {
    log::warn!(target: "wine-manager", "{key}: {error}");
    ui_thread::invoke(move |cx| toast::error_with(tr(key), error, toast::DEFAULT_MS, cx));
}

fn home() -> PathBuf {
    hydra_core::wine::home()
}

fn preferences() -> Map<String, Value> {
    prefs::get()
}

fn default_proton(prefs: &Map<String, Value>) -> Option<PathBuf> {
    prefs.get(DEFAULT_PROTON)?.as_str().map(PathBuf::from)
}

fn library_games(prefs: &Map<String, Value>) -> Vec<Game> {
    let records = app::db()
        .entries::<Map<String, Value>>(keys::GAMES)
        .unwrap_or_default();
    records
        .iter()
        .filter_map(|(key, record)| library_game(key, record, prefs))
        .collect()
}

fn library_game(
    key: &str,
    record: &Map<String, Value>,
    prefs: &Map<String, Value>,
) -> Option<Game> {
    let mut game = library::game_of(key, record, Some(prefs))?;
    let managed = (record.get("shop").and_then(Value::as_str) == Some("epic"))
        .then(|| record.get("objectId").and_then(Value::as_str))
        .flatten()
        .and_then(|id| epic_linux::game_compatibility("epic", id));
    if let Some(managed) = managed {
        game.prefix = PathBuf::from(managed.wine_prefix_path);
    }
    Some(game)
}

#[derive(Clone, Debug, PartialEq)]
pub struct MissingBackup {
    pub prefix: PathBuf,
    pub archive: PathBuf,
}

impl MissingBackup {
    pub fn is_back(&self) -> bool {
        self.archive.is_file()
    }

    pub fn start_fresh(&self) -> Result<(), String> {
        let state = launch::state_path().ok_or("there is no app folder")?;
        prefix::start_fresh(&self.prefix, &state)
    }
}

pub fn hold_for_backup(shop: &str, object_id: &str) -> bool {
    let Some(state) = launch::state_path().filter(|state| !prefix::pending(state).is_empty())
    else {
        return false;
    };
    let key = keys::game(shop, object_id);
    let record: Option<Map<String, Value>> = app::db().get_in(keys::GAMES, &key);
    let Some(game) = record.and_then(|record| library_game(&key, &record, &preferences())) else {
        return false;
    };
    let Some(archive) = prefix::missing_backup(&game.prefix, &state) else {
        return false;
    };
    let missing = MissingBackup {
        prefix: game.prefix,
        archive,
    };
    let id = GameId::new(shop, object_id);
    ui_thread::invoke(move |cx| {
        crate::saves::ask(id, game.title, crate::saves::Held::backup(missing), cx)
    });
    true
}

fn save_store() -> Option<Store> {
    let ctx = hydra_cloud_save::ctx::try_ctx()?;
    local::open(&ctx).ok().flatten()
}

fn game_id(key: &str) -> Option<GameId> {
    let (shop, object_id) = key.split_once(':')?;
    Some(GameId::new(shop, object_id))
}

fn backups_of(store: Option<&Store>, row: &Prefix) -> Option<PathBuf> {
    let key = &row.games.iter().map(|game| &game.key).min()?;
    let saves = store.and_then(|store| Some(store.game_dir(&game_id(key)?)));
    let data = hydra_db::paths::native_user_data()?;
    Some(library::backup_dir(saves.as_deref(), &data, key))
}

fn scan() -> Snapshot {
    let prefs = preferences();
    let default = default_proton(&prefs);
    let games = library_games(&prefs);
    let found = library::installed(&home(), own_tools_dir().as_deref());
    let versions = found
        .iter()
        .map(|version| {
            let mut users = library::users_of(&version.path, &games);
            users.sort_by(|a, b| hydra_core::library::locale_compare(&a.title, &b.title));
            Version {
                size: library::folder_size(&version.path),
                used_by: users.iter().map(|game| game.key.clone()).collect(),
                used_titles: users.iter().map(|game| game.title.clone()).collect(),
                is_default: default.as_deref().is_some_and(|default| {
                    default.canonicalize().is_ok_and(|it| it == version.path)
                }),
                unused: library::is_unused(version, &games, default.as_deref()),
                update: update_of(version, &found),
                installed: version.clone(),
            }
        })
        .collect();

    let state = launch::state_path();
    let pending = state.as_deref().map(prefix::pending).unwrap_or_default();
    let store = save_store();
    let mut prefixes = Vec::new();
    let mut deleted = Vec::new();
    let mut backups_bytes = 0;
    for row in library::group(games) {
        if let Some(dir) = backups_of(store.as_ref(), &row) {
            backups_bytes += backup::list(&dir).iter().map(|one| one.size).sum::<u64>();
        }
        let waiting = pending.get(&row.path).and_then(|archive| {
            let dir = archive.parent()?;
            backup::list(dir)
                .into_iter()
                .find(|one| one.path == *archive)
        });
        if let Some(backup) = waiting {
            deleted.push(Deleted {
                titles: row.games.iter().map(|game| game.title.clone()).collect(),
                path: row.path,
                backup,
            });
        } else if backup::drive_root(&row.path).is_some() {
            prefixes.push(PrefixRow {
                size: library::folder_size(&row.path),
                prefix: row,
            });
        }
    }

    Snapshot {
        versions,
        prefixes,
        deleted,
        backups_bytes,
        has_save_folder: store.is_some(),
        default_proton: default,
    }
}

fn update_of(version: &Installed, all: &[Installed]) -> Option<Release> {
    let list = releases_of(version.tool?)?;
    library::update_for(version, all, &list)
}

pub fn refresh() {
    let start = with(|state| {
        state.rescan = state.scanning;
        !std::mem::replace(&mut state.scanning, true)
    });
    if !start {
        return;
    }
    background("wine-manager-scan", || {
        loop {
            let found = Arc::new(scan());
            let tools: HashSet<&'static str> = found
                .versions
                .iter()
                .filter_map(|version| version.installed.tool.map(Tool::id))
                .collect();
            with(|state| state.snapshot = Some(found));
            repaint();
            for tool in Tool::ALL
                .into_iter()
                .filter(|tool| tools.contains(tool.id()))
            {
                load_releases(tool);
            }
            let again = with(|state| {
                state.scanning = state.rescan;
                std::mem::take(&mut state.rescan)
            });
            if !again {
                break;
            }
        }
    });
}

fn load_releases(tool: Tool) {
    let wanted = with(|state| {
        let fresh = state
            .releases
            .get(tool.id())
            .is_some_and(|(at, _)| at.elapsed() < FRESH);
        !fresh && state.loading.insert(tool.id())
    });
    if !wanted {
        return;
    }
    repaint();
    let fetched = releases::fetch_releases(tool);
    with(|state| {
        state.loading.remove(tool.id());
        match &fetched {
            Ok(list) => {
                state
                    .releases
                    .insert(tool.id(), (Instant::now(), Arc::new(list.clone())));
            }
            Err(error) => log::warn!(target: "wine-manager", "{}: {error}", tool.label()),
        }
    });
    if fetched.is_ok() {
        with_updates(tool);
    }
    repaint();
}

fn with_updates(tool: Tool) {
    let Some(current) = snapshot() else {
        return;
    };
    let all: Vec<Installed> = current
        .versions
        .iter()
        .map(|version| version.installed.clone())
        .collect();
    let mut next = (*current).clone();
    for version in next
        .versions
        .iter_mut()
        .filter(|version| version.installed.tool == Some(tool))
    {
        version.update = update_of(&version.installed, &all);
    }
    with(|state| state.snapshot = Some(Arc::new(next)));
}

pub fn browse(tool: Tool) {
    background("wine-manager-releases", move || load_releases(tool));
}

pub fn cancel(release: &Release) {
    if let Some(download) = download_of(release) {
        download.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn download(release: Release, replaces: Option<PathBuf>) {
    let download = Arc::new(Download {
        release,
        done: AtomicU64::new(0),
        cancel: AtomicBool::new(false),
    });
    let stem = download.release.stem.clone();
    let added = with(|state| {
        let new = !state.downloads.contains_key(&stem);
        if new {
            state.downloads.insert(stem.clone(), download.clone());
        }
        new
    });
    if !added {
        return;
    }
    repaint();
    background("wine-manager-download", move || {
        let installed = own_tools_dir()
            .ok_or_else(|| "there is no app folder".to_string())
            .and_then(|own| {
                let mut shown = Instant::now();
                install::install(
                    &download.release,
                    &library::install_dir(&home(), &own),
                    &mut |done| {
                        download.done.store(done, Ordering::Relaxed);
                        if shown.elapsed() > Duration::from_millis(200) {
                            shown = Instant::now();
                            repaint();
                        }
                        !download.cancel.load(Ordering::Relaxed)
                    },
                )
            });
        with(|state| state.downloads.remove(&stem));
        match installed {
            Ok(folder) => {
                ui_thread::invoke(move |cx| {
                    if let Some(old) = replaces {
                        switch_games(&old, Some(&folder), cx);
                    }
                    let name = folder.file_name().unwrap_or_default().to_string_lossy();
                    let text = tr_with("wine_manager.installed", &[("name", name.as_ref().into())]);
                    toast::success(text, cx);
                    refresh();
                });
            }
            Err(_) if download.cancel.load(Ordering::Relaxed) => {}
            Err(error) => report("wine_manager.download_failed", error),
        }
        repaint();
    });
}

fn switch_games(old: &Path, new: Option<&Path>, cx: &mut App) {
    let db = app::db();
    let records = db
        .entries::<Map<String, Value>>(keys::GAMES)
        .unwrap_or_default();
    for (key, mut record) in records {
        if !library::repoint(&mut record, "protonPath", old, new) {
            continue;
        }
        let updated = hydra_core::library_actions::update_game_record(&db, &key, |game| {
            library::repoint(game, "protonPath", old, new);
        });
        if let Err(error) = updated {
            log::warn!(target: "wine-manager", "{key}: {error}");
        }
    }
    let mut current = preferences();
    if library::repoint(&mut current, DEFAULT_PROTON, old, new) {
        let new = new.map_or(Value::Null, |new| json!(new.to_string_lossy()));
        prefs::update(Map::from_iter([(DEFAULT_PROTON.to_string(), new)]), cx);
    }
    crate::shell::reload_library(cx);
}

pub fn remove(versions: Vec<PathBuf>, cx: &mut App) {
    let games = library_games(&preferences());
    let mut removable = Vec::new();
    for path in versions {
        let users = library::users_of(&path, &games);
        let checked = if users.iter().any(|game| games::is_running_now(&game.key)) {
            Err(tr("wine_manager.game_running").to_string())
        } else {
            library::check_tool(&path, &home(), own_tools_dir().as_deref())
        };
        match checked {
            Ok(()) => {
                switch_games(&path, None, cx);
                removable.push(path);
            }
            Err(error) => report("wine_manager.remove_failed", error),
        }
    }
    background("wine-manager-remove", move || {
        for path in removable {
            if let Err(error) = library::remove_version(&path, &home(), own_tools_dir().as_deref())
            {
                report("wine_manager.remove_failed", error);
            }
        }
        refresh();
    });
}

pub fn remove_unused(cx: &mut App) {
    let Some(current) = snapshot() else {
        return;
    };
    let unused = current
        .versions
        .iter()
        .filter(|version| version.unused && !version.installed.tool.is_some_and(Tool::steam_only))
        .map(|version| version.installed.path.clone())
        .collect();
    remove(unused, cx);
}

fn save_bytes(row: &Prefix) -> u64 {
    let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
        return 0;
    };
    let real = row.path.canonicalize().unwrap_or_else(|_| row.path.clone());
    let found: HashMap<PathBuf, u64> = row
        .games
        .iter()
        .filter_map(|game| local::save_files(&ctx, &game_id(&game.key)?).ok())
        .flatten()
        .filter(|(path, _)| path.starts_with(&row.path) || path.starts_with(&real))
        .collect();
    found.values().sum()
}

pub fn summary(
    row: Prefix,
    then: impl FnOnce(Result<(Summary, u64), String>, &mut App) + Send + 'static,
) {
    background("wine-manager-summary", move || {
        let proton = row.games.iter().find_map(|game| game.proton.clone());
        let fresh = library::fresh_registry(proton.as_deref());
        let found = backup::summary(&row.path, fresh.as_deref())
            .map(|found| (found, save_bytes(&row).min(found.bytes)));
        ui_thread::invoke(move |cx| then(found, cx));
    });
}

fn snapshot_saves(row: &Prefix) -> Result<(), String> {
    let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
        return Ok(());
    };
    if local::settings(&ctx).folder.is_none() {
        return Ok(());
    }
    for id in row.games.iter().filter_map(|game| game_id(&game.key)) {
        local::take(&ctx, &id).map_err(|error| format!("saving the game's saves: {error}"))?;
    }
    Ok(())
}

fn set_prefix(row: &Prefix, path: &Path) -> Result<(), String> {
    let db = app::db();
    for game in &row.games {
        hydra_core::library_actions::update_game_record(&db, &game.key, |record| {
            record.insert("winePrefixPath".into(), json!(path.to_string_lossy()));
        })
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn run(row: &Prefix, action: &Action) -> Result<(), String> {
    if is_running(row) {
        return Err(tr("wine_manager.game_running").to_string());
    }
    let _held = launch::hold(&row.path).ok_or_else(|| tr("wine_manager.busy").to_string())?;
    let state = launch::state_path().ok_or("there is no app folder")?;
    let store = save_store();
    let backups = backups_of(store.as_ref(), row).ok_or("there is no backup folder")?;
    let first = row.games.first().ok_or("no game uses this prefix")?;
    let proton = first.proton.as_deref();
    let fresh = library::fresh_registry(proton);
    let home = home();
    let target = Target {
        prefix: &row.path,
        home: &home,
        fresh: fresh.as_deref(),
        backups: &backups,
    };
    prefix::check_removable(&row.path, &home)?;
    snapshot_saves(row)?;
    match action {
        Action::Delete => prefix::delete(&target, &state),
        Action::Recreate => prefix::recreate(&target, &mut |at| {
            let object_id = first.key.split_once(':').map(|(_, id)| id);
            hydra_launch::umu::prepare_prefix(at, proton, object_id, Some(&first.key), false)
        }),
        Action::Move(to) => {
            prefix::move_to(&target, to)?;
            let Err(failed) = set_prefix(row, to) else {
                return Ok(());
            };
            prefix::move_to(
                &Target {
                    prefix: to,
                    ..target
                },
                &row.path,
            )?;
            set_prefix(row, &row.path)?;
            Err(failed)
        }
    }
}

pub fn act(row: Prefix, action: Action) {
    if !with(|state| state.busy.insert(row.path.clone())) {
        return;
    }
    repaint();
    background("wine-manager-prefix", move || {
        let done = run(&row, &action);
        with(|state| state.busy.remove(&row.path));
        match done {
            Ok(()) => ui_thread::invoke(move |cx| {
                toast::success(
                    tr(match action {
                        Action::Recreate => "wine_manager.recreated",
                        Action::Delete => "wine_manager.deleted",
                        Action::Move(_) => "wine_manager.moved",
                    }),
                    cx,
                );
                crate::shell::reload_library(cx);
            }),
            Err(error) => report("wine_manager.prefix_failed", error),
        }
        refresh();
        repaint();
    });
}

pub fn delete_backup(path: PathBuf, archive: PathBuf) {
    background("wine-manager-forget", move || {
        let forgot = launch::state_path()
            .zip(archive.parent())
            .ok_or_else(|| "there is no backup folder".to_string())
            .and_then(|(state, dir)| prefix::forget(&path, dir, &state));
        if let Err(error) = forgot {
            report("wine_manager.prefix_failed", error);
        }
        refresh();
    });
}

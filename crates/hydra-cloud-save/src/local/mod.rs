//! Save snapshots in a folder of the user's, in place of Hydra Cloud.
//!
//! [`store`] is the folder. This is the rest: what a game's saves are now
//! (the cloud save engine's scan), taking and restoring snapshots, and what
//! to do before a launch when another PC added some. Nothing here needs an
//! account or a server; the save locations come from the cached Ludusavi
//! rules.
//!
//! What only concerns this PC is in `local-saves.json` in the data folder:
//! where the save folder is, the limits, and which snapshots the saves on
//! this PC already contain.

pub mod store;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cloud_save::restore::replace_restore_targets;
use crate::context::{self, GameContext, Overrides};
use crate::ctx::{game_str, Ctx};
use crate::error::{fail, Error, Result};
use crate::launch::PreparedPrefix;
use crate::model::{FileIdentity, GameId, ManifestSnapshot, RestoreManifest, SnapshotFile};
use crate::restore;
use crate::restore_plan;
use crate::snapshot::{self, LocalSnapshot, SourceFile};
use crate::{custom_path_store, util};

pub use store::{Cause, Entry, Keep, Kind, Note, Period, Seen, Snapshot, Store};

/// Minutes between the snapshots of a game that is running.
pub const DEFAULT_TIMER: u32 = 30;
/// A snapshot this big is worth a word: mods or caches are likely in it.
pub const LARGE_BYTES: u64 = 500 * 1024 * 1024;
/// How often a snapshot is tried while the game is writing its saves.
const ATTEMPTS: u32 = 6;

// ---- this PC's settings ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// The save folder. None: saves aren't kept.
    pub folder: Option<PathBuf>,
    /// The first-run question was answered.
    pub asked: bool,
    pub device: String,
    pub device_name: String,
    /// The newest automatic snapshots kept per game; 0 keeps all.
    pub limit: u32,
    pub timeline: [u32; 5],
    /// Settings files are snapshotted too.
    pub settings_files: bool,
    /// Minutes between snapshots while a game runs; 0: none.
    pub timer: u32,
    pub games: BTreeMap<String, GameSettings>,
    /// Files no snapshot uses, and since when (unix seconds).
    unused: BTreeMap<String, i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GameSettings {
    /// No automatic snapshots.
    pub off: bool,
    /// Instead of the general limit.
    pub limit: Option<u32>,
    pub timeline: Option<[u32; 5]>,
    /// Instead of the general setting.
    pub settings_files: Option<bool>,
    /// Instead of the general timer.
    pub timer: Option<u32>,
    /// Patterns of files to leave out (mods).
    pub exclude: Vec<String>,
    /// The snapshots this PC's saves come from.
    seen: Seen,
    /// The saves' hash at the last snapshot or restore.
    hash: Option<String>,
    /// The user started over: no saves here is on purpose.
    fresh: bool,
}

impl GameSettings {
    pub fn keep(&self, general: &Settings) -> Option<Keep> {
        if self.limit.is_none() && self.timeline.is_none() {
            return None;
        }
        Some(Keep {
            recent: self.limit.unwrap_or(general.limit),
            periods: self.timeline.unwrap_or(general.timeline),
        })
    }

    pub fn set_keep(&mut self, keep: Option<Keep>) {
        self.limit = keep.map(|k| k.recent);
        self.timeline = keep.map(|k| k.periods);
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folder: None,
            asked: false,
            device: uuid::Uuid::new_v4().simple().to_string(),
            device_name: util::hostname().unwrap_or_else(|| "PC".into()),
            limit: Keep::STANDARD.recent,
            timeline: Keep::STANDARD.periods,
            settings_files: false,
            timer: DEFAULT_TIMER,
            games: BTreeMap::new(),
            unused: BTreeMap::new(),
        }
    }
}

impl Settings {
    pub fn game(&self, game: &GameId) -> GameSettings {
        self.games
            .get(&game.level_key())
            .cloned()
            .unwrap_or_default()
    }

    pub fn keep(&self) -> Keep {
        Keep {
            recent: self.limit,
            periods: self.timeline,
        }
    }

    pub fn set_keep(&mut self, keep: Keep) {
        self.limit = keep.recent;
        self.timeline = keep.periods;
    }

    pub fn keep_of(&self, game: &GameId) -> Keep {
        self.game(game).keep(self).unwrap_or_else(|| self.keep())
    }

    /// Minutes between the game's snapshots while it runs; 0: none, which
    /// is also so when it takes no automatic ones.
    pub fn timer_of(&self, game: &GameId) -> u32 {
        let own = self.game(game);
        if own.off {
            return 0;
        }
        own.timer.unwrap_or(self.timer)
    }

    pub fn settings_files_of(&self, game: &GameId) -> bool {
        self.game(game)
            .settings_files
            .unwrap_or(self.settings_files)
    }
}

static SETTINGS: Mutex<()> = Mutex::new(());
/// One snapshot, restore or removal at a time.
// One lock for all games; a lock per game when two are played at once.
static WORK: Mutex<()> = Mutex::new(());

fn lock(mutex: &'static Mutex<()>) -> MutexGuard<'static, ()> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn read_settings(ctx: &Ctx) -> Result<Settings> {
    let path = ctx.user_data.join("local-saves.json");
    match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(settings) => return Ok(settings),
            Err(error) => {
                log::error!("[Saves] local-saves.json is damaged, starting a new one: {error}");
                let _ = std::fs::rename(&path, path.with_extension("json.damaged"));
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return fail(format!("local_saves_io: read {}: {error}", path.display()));
        }
    }
    // the device id must stay the same from now on
    let settings = Settings::default();
    if let Err(error) = store::write_json(&path, &settings) {
        log::error!("[Saves] Couldn't write local-saves.json: {error}");
    }
    Ok(settings)
}

pub fn settings(ctx: &Ctx) -> Settings {
    let _lock = lock(&SETTINGS);
    read_settings(ctx).unwrap_or_else(|error| {
        log::error!("[Saves] {error}");
        Settings::default()
    })
}

pub fn update_settings(ctx: &Ctx, change: impl FnOnce(&mut Settings)) -> Result<Settings> {
    let _lock = lock(&SETTINGS);
    let mut settings = read_settings(ctx)?;
    let before = settings.clone();
    change(&mut settings);
    // most snapshots change nothing: no disk write for those
    if settings != before {
        store::write_json(&ctx.user_data.join("local-saves.json"), &settings)?;
    }
    Ok(settings)
}

pub fn update_game(ctx: &Ctx, game: &GameId, change: impl FnOnce(&mut GameSettings)) -> Result<()> {
    update_settings(ctx, |s| {
        change(s.games.entry(game.level_key()).or_default())
    })
    .map(|_| ())
}

/// Uses `folder` from now on: a new one, or one that has snapshots already.
pub fn use_folder(ctx: &Ctx, folder: &Path, create: bool) -> Result<()> {
    if create {
        Store::create(folder)?;
    } else {
        Store::open(folder)?;
    }
    update_settings(ctx, |s| {
        s.folder = Some(folder.to_path_buf());
        s.asked = true;
    })
    .map(|_| ())
}

/// The save folder; None when the user has none.
pub fn open(ctx: &Ctx) -> Result<Option<Store>> {
    settings(ctx)
        .folder
        .map(|folder| Store::open(&folder))
        .transpose()
}

fn require(ctx: &Ctx) -> Result<Store> {
    open(ctx)?.ok_or_else(|| Error::new("local_saves_no_folder"))
}

pub fn list(ctx: &Ctx, game: &GameId) -> Result<Vec<Entry>> {
    Ok(match open(ctx)? {
        Some(store) => store.list(game)?.entries,
        None => Vec::new(),
    })
}

pub fn set_note(ctx: &Ctx, game: &GameId, id: &str, note: &Note) -> Result<()> {
    require(ctx)?.put_note(game, id, note)
}

pub fn delete(ctx: &Ctx, game: &GameId, ids: &[String]) -> Result<()> {
    let _work = lock(&WORK);
    remove(ctx, &require(ctx)?, game, ids)
}

fn remove(ctx: &Ctx, store: &Store, game: &GameId, ids: &[String]) -> Result<()> {
    let settings = settings(ctx);
    let mut unused = settings.unused.clone();
    let result = store.remove(
        game,
        ids,
        &settings.device,
        &mut unused,
        chrono::Utc::now().timestamp(),
    );
    if unused != settings.unused {
        update_settings(ctx, |s| s.unused = unused)?;
    }
    result
}

/// The save locations the user added: as stored, and on this PC.
pub fn save_folders(ctx: &Ctx, game: &GameId) -> Result<Vec<(String, String)>> {
    let context = context::game_context(ctx, game, None)?;
    let context = crate::custom_path::context_from_path_context(&context.path_context);
    let bindings = crate::custom_path_store::bindings(ctx, game, &context)?;
    Ok(bindings
        .ready
        .into_iter()
        .map(|p| (p.raw_path, p.path))
        .chain(
            bindings
                .unresolved
                .into_iter()
                .map(|p| (p.raw_path.clone(), p.raw_path)),
        )
        .collect())
}

pub fn remove_save_folder(ctx: &Ctx, game: &GameId, raw_path: &str) -> Result<()> {
    crate::custom_path_store::remove(ctx, game, raw_path)
}

/// Where the game's saves are: the folder a picker should open in.
pub fn save_files(ctx: &Ctx, game: &GameId) -> Result<Vec<(PathBuf, u64)>> {
    let context = context::game_context(ctx, game, None)?;
    Ok(scan(ctx, game, &context, &settings(ctx))?
        .files
        .into_iter()
        .map(|file| (PathBuf::from(file.absolute_path), file.size_bytes))
        .collect())
}

pub fn saves_location(ctx: &Ctx, game: &GameId) -> Result<Option<PathBuf>> {
    Ok(save_paths(ctx, game)?
        .first()
        .and_then(|(absolute, relative)| location(absolute, relative))
        .map(Path::to_path_buf))
}

/// Leaves a save file or folder the user picked out of the game's snapshots.
pub fn exclude(ctx: &Ctx, game: &GameId, chosen: &Path) -> Result<()> {
    let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let files: Vec<(PathBuf, String)> = save_paths(ctx, game)?
        .into_iter()
        .map(|(absolute, relative)| (real(&absolute), relative))
        .collect();
    let Some(pattern) = pattern_for(&files, &real(chosen), chosen.is_dir()) else {
        return fail("local_saves_exclude_nothing");
    };
    update_game(ctx, game, |g| {
        if !g.exclude.contains(&pattern) {
            g.exclude.push(pattern);
        }
    })
}

/// Every save file found: where it is, and its path under its location.
fn save_paths(ctx: &Ctx, game: &GameId) -> Result<Vec<(PathBuf, String)>> {
    let context = context::game_context(ctx, game, None)?;
    let local = snapshot::build(ctx, game, &context, None, &[], None)?;
    Ok(local
        .source_files
        .iter()
        .map(|f| (PathBuf::from(&f.absolute_path), f.relative_path.clone()))
        .collect())
}

/// The location a file was found in: its path without the part under it.
fn location<'a>(absolute: &'a Path, relative: &str) -> Option<&'a Path> {
    absolute
        .ancestors()
        .nth(Path::new(relative).components().count())
}

/// `name` as a pattern for itself. (`globset::escape` leaves braces as they
/// are.)
fn literal(name: &str) -> String {
    let last = name.chars().count().saturating_sub(1);
    name.chars()
        .enumerate()
        .map(|(i, c)| match c {
            '?' | '*' | '[' | ']' | '{' | '}' => format!("[{c}]"),
            // `patterns` trims what the user typed
            ' ' if i == 0 || i == last => "[ ]".into(),
            c => c.to_string(),
        })
        .collect()
}

/// The pattern that leaves out `chosen` and nothing beside it. None: there
/// are no saves there, or it is a whole location or more.
// Patterns are relative, so the same path in a second location goes too.
fn pattern_for(files: &[(PathBuf, String)], chosen: &Path, folder: bool) -> Option<String> {
    files.iter().find_map(|(absolute, relative)| {
        if !absolute.starts_with(chosen) {
            return None;
        }
        let under = chosen.strip_prefix(location(absolute, relative)?).ok()?;
        let under = under.to_str().filter(|u| !u.is_empty())?;
        let escaped = literal(under);
        Some(if folder {
            format!("{escaped}/**")
        } else {
            escaped
        })
    })
}

// ---- what is on this PC ----

/// Patterns as the user writes them; `*` goes into subfolders too.
pub fn patterns(exclude: &[String]) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in exclude.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let glob = GlobBuilder::new(pattern)
            .case_insensitive(true)
            .build()
            .map_err(|_| Error::new(format!("local_saves_bad_pattern: {pattern}")))?;
        set.add(glob);
    }
    set.build().map_err(|e| Error::new(e.to_string()))
}

/// The game's saves as they are now, without what the settings leave out.
struct Scan {
    local: LocalSnapshot,
    files: Vec<SourceFile>,
    hash: String,
    scanned: Vec<String>,
    /// The rules that only find settings files.
    settings_rules: HashSet<String>,
}

/// Found by settings rules only.
fn is_settings_file(file: &SourceFile, settings_rules: &HashSet<String>) -> bool {
    settings_rules.contains(&file.rule_id)
        && file
            .provenance
            .iter()
            .filter_map(|p| p.split_once(':'))
            .all(|(_, rule)| settings_rules.contains(rule))
}

fn scan(ctx: &Ctx, game: &GameId, context: &GameContext, settings: &Settings) -> Result<Scan> {
    let local = snapshot::build(ctx, game, context, None, &[], None)?;
    let settings_rules: HashSet<String> = custom_path_store::approved_rules(ctx, game, context)?
        .into_iter()
        .filter(|r| r.tags.iter().any(|t| t == "config") && !r.tags.iter().any(|t| t == "save"))
        .map(|r| r.rule_id)
        .collect();
    let exclude = patterns(&settings.game(game).exclude)?;
    let with_settings = settings.settings_files_of(game);
    let files: Vec<SourceFile> = local
        .source_files
        .iter()
        .filter(|f| with_settings || !is_settings_file(f, &settings_rules))
        .filter(|f| !exclude.is_match(&f.relative_path))
        .cloned()
        .collect();
    let listed: Vec<SnapshotFile> = files.iter().map(SourceFile::snapshot_file).collect();
    let variants = used_variants(&local, &listed);
    let hash = snapshot::aggregate_hash(&variants, &listed)?;
    let unfinished: HashSet<&String> = local
        .coverage
        .iter()
        .filter(|c| !c.enumerated_completely)
        .filter_map(|c| c.raw_path.as_ref())
        .collect();
    let scanned = util::sorted_unique(
        local
            .coverage
            .iter()
            .filter_map(|c| c.raw_path.as_ref())
            .filter(|raw| !unfinished.contains(raw))
            .cloned(),
    );
    Ok(Scan {
        files,
        hash,
        scanned,
        settings_rules,
        local,
    })
}

fn used_variants(
    local: &LocalSnapshot,
    files: &[SnapshotFile],
) -> Vec<crate::model::SnapshotVariant> {
    local
        .variants
        .iter()
        .filter(|v| files.iter().any(|f| f.variant_id == v.variant_id))
        .cloned()
        .collect()
}

// ---- taking a snapshot ----

/// The running games whose `every` minutes have passed. `since` is this
/// function's own record: when each was last due, or was first seen running.
pub fn due(
    since: &mut HashMap<String, Instant>,
    running: &[String],
    now: Instant,
    every: impl Fn(&str) -> u32,
) -> Vec<String> {
    since.retain(|game, _| running.contains(game));
    let mut due = Vec::new();
    for game in running {
        let from = since.entry(game.clone()).or_insert(now);
        let minutes = u64::from(every(game));
        if minutes > 0 && now.duration_since(*from) >= Duration::from_secs(minutes * 60) {
            *from = now;
            due.push(game.clone());
        }
    }
    due
}

#[derive(Clone, Debug)]
pub enum Taken {
    New(Box<Snapshot>),
    /// The newest snapshot already has these saves.
    Unchanged,
    /// The game has no saves on this PC.
    NoSaves,
}

pub fn take(ctx: &Ctx, game: &GameId) -> Result<Taken> {
    let _work = lock(&WORK);
    let store = require(ctx)?;
    let context = context::game_context(ctx, game, None)?;
    take_with(ctx, &store, game, &context, Kind::Manual, None, None)
}

pub fn take_automatic(ctx: &Ctx, game: &GameId, cause: Cause) -> Result<Taken> {
    let _work = lock(&WORK);
    let store = require(ctx)?;
    let context = context::game_context(ctx, game, None)?;
    let automatic = Kind::Automatic;
    let taken = take_with(ctx, &store, game, &context, automatic, Some(cause), None)?;
    let entries = store.list(game)?.entries;
    let settings = settings(ctx);
    let keep = settings.keep_of(game);
    let old = store::over_limit(&entries, &settings.device, &keep, &chrono::Local);
    remove(ctx, &store, game, &old)?;
    Ok(taken)
}

fn take_with(
    ctx: &Ctx,
    store: &Store,
    game: &GameId,
    context: &GameContext,
    kind: Kind,
    cause: Option<Cause>,
    restoring: Option<&Snapshot>,
) -> Result<Taken> {
    let settings = settings(ctx);
    let mut problem = Error::new("local_saves_changing");
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(1));
        }
        let scan = match scan(ctx, game, context, &settings) {
            Ok(scan) => scan,
            // a file went away or grew under the scan
            Err(error) if ctx.game_running(game) => {
                problem = error;
                continue;
            }
            Err(error) => return Err(error),
        };
        if scan.files.is_empty() {
            return Ok(Taken::NoSaves);
        }
        let entries = store.list(game)?.entries;
        let state = settings.game(game);
        if kind != Kind::Manual && already_there(&entries, &state.seen, &scan.hash, kind) {
            update_game(ctx, game, |g| g.hash = Some(scan.hash))?;
            return Ok(Taken::Unchanged);
        }
        let mut copied = true;
        for file in &scan.files {
            if !store.put_file(
                game,
                Path::new(&file.absolute_path),
                &file.hash,
                file.size_bytes,
            )? {
                copied = false;
                break;
            }
        }
        // the files belong together only if none changed while they were
        // copied one after the other
        if !copied || self::scan(ctx, game, context, &settings).map(|s| s.hash)? != scan.hash {
            // the hashes are cached by time and size: read the files again
            let _ = ctx.db.delete_in(
                hydra_db::keys::CLOUD_SAVE_LOCAL_HASH_CACHE,
                &game.level_key(),
            );
            problem = Error::new("local_saves_changing");
            continue;
        }
        let files: Vec<SnapshotFile> = scan.files.iter().map(SourceFile::snapshot_file).collect();
        let mut seen = state.seen.clone();
        let last = entries
            .iter()
            .filter_map(|e| e.snapshot.seen.get(&settings.device))
            .chain(seen.get(&settings.device))
            .max()
            .copied()
            .unwrap_or(0);
        seen.insert(settings.device.clone(), last.saturating_add(1));
        let now = chrono::Utc::now();
        let snapshot = Snapshot {
            format: 1,
            id: format!(
                "{}-{}",
                now.format("%Y%m%dT%H%M%S%3f"),
                &uuid::Uuid::new_v4().simple().to_string()[..8]
            ),
            created_at: now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            kind,
            cause,
            restoring: restoring.map(|s| s.created_at.clone()),
            device: settings.device.clone(),
            device_name: settings.device_name.clone(),
            seen: seen.clone(),
            shop: game.shop.clone(),
            object_id: game.object_id.clone(),
            title: game_str(context.game.as_ref(), "title")
                .unwrap_or_default()
                .to_string(),
            hash: scan.hash.clone(),
            scanned: scan.scanned.clone(),
            settings_files: settings.settings_files_of(game),
            exclude: state.exclude.clone(),
            variants: used_variants(&scan.local, &files),
            files,
        };
        store.put_snapshot(game, &snapshot)?;
        update_game(ctx, game, |g| {
            g.seen = seen;
            g.hash = Some(scan.hash);
            g.fresh = false;
        })?;
        log::info!(
            "[Saves] Snapshot {} of {}: {} files, {} bytes",
            snapshot.id,
            game.level_key(),
            snapshot.files.len(),
            snapshot.size()
        );
        return Ok(Taken::New(Box::new(snapshot)));
    }
    Err(problem)
}

/// Whether taking these saves again would add nothing. An automatic snapshot
/// is still due when other PCs' newest one isn't these saves.
fn already_there(entries: &[Entry], seen: &Seen, hash: &str, kind: Kind) -> bool {
    if kind == Kind::BeforeRestore {
        return entries
            .iter()
            .any(|e| e.complete && e.snapshot.hash == hash);
    }
    let heads = store::heads(entries);
    matches!(heads.as_slice(), [only]
        if only.complete && only.snapshot.hash == hash && only.snapshot.is_in(seen))
}

// ---- restoring ----

/// Puts a snapshot's saves in place, after keeping the ones that are there.
/// Returns how many files have no place on this PC.
pub fn restore(ctx: &Ctx, game: &GameId, id: &str) -> Result<usize> {
    let _work = lock(&WORK);
    let context = context::game_context(ctx, game, None)?;
    restore_with(ctx, &require(ctx)?, game, &context, id)
}

fn restore_with(
    ctx: &Ctx,
    store: &Store,
    game: &GameId,
    context: &GameContext,
    id: &str,
) -> Result<usize> {
    if ctx.game_running(game) {
        return fail("local_saves_game_running");
    }
    let entries = store.list(game)?.entries;
    let Some(entry) = entries.iter().find(|e| e.snapshot.id == id) else {
        return fail("local_saves_snapshot_missing");
    };
    if !entry.complete {
        return fail("local_saves_snapshot_incomplete");
    }
    let snapshot = &entry.snapshot;
    take_with(
        ctx,
        store,
        game,
        context,
        Kind::BeforeRestore,
        None,
        Some(snapshot),
    )?;
    let temp = ctx
        .user_data
        .join(format!("saves-restore-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&temp).map_err(|e| Error::new(format!("local_saves_io: {e}")))?;
    let result = put_in_place(ctx, store, game, context, snapshot, &temp);
    let _ = std::fs::remove_dir_all(&temp);
    let left_out = result?;
    let now = scan(ctx, game, context, &settings(ctx))?;
    update_game(ctx, game, |g| {
        store::merge(&mut g.seen, &snapshot.seen);
        g.hash = Some(now.hash);
        g.fresh = false;
    })?;
    log::info!(
        "[Saves] Restored {id} of {} ({left_out} files left out)",
        game.level_key()
    );
    Ok(left_out)
}

fn put_in_place(
    ctx: &Ctx,
    store: &Store,
    game: &GameId,
    context: &GameContext,
    snapshot: &Snapshot,
    temp: &Path,
) -> Result<usize> {
    let settings = settings(ctx);
    let exclude = patterns(&settings.game(game).exclude)?;
    let files: Vec<SnapshotFile> = snapshot
        .files
        .iter()
        .filter(|f| !exclude.is_match(&f.relative_path))
        .cloned()
        .collect();
    // where each file goes comes from this PC's own rules, never from the
    // snapshot: it may have been written by anyone the folder is shared with
    let manifest = RestoreManifest {
        snapshot: ManifestSnapshot {
            id: snapshot.id.clone(),
            version: 1,
            shop: game.shop.clone(),
            object_id: game.object_id.clone(),
        },
        custom_path_raw_paths: Vec::new(),
        variants: snapshot
            .variants
            .iter()
            .filter(|v| files.iter().any(|f| f.variant_id == v.variant_id))
            .cloned()
            .collect(),
        files,
    };
    let plan =
        restore_plan::resolve_targets(ctx, &manifest, Some(&context.path_context), None, None)?;
    for (file, reason) in plan.blocked.iter().chain(&plan.deferred) {
        log::warn!(
            "[Saves] No place for {} {}: {reason}",
            file.raw_path,
            file.relative_path
        );
    }
    let left_out = plan.blocked.len() + plan.deferred.len();
    if plan.actions.is_empty() && left_out > 0 {
        return fail("local_saves_no_place");
    }
    // every file is taken out and checked before anything is replaced
    let mut replacements = Vec::new();
    for action in &plan.actions {
        let file = &action.file;
        let mut target = json!({
            "variantId": file.variant_id,
            "rawPath": file.raw_path,
            "relativePath": file.relative_path,
            "targetPath": action.target_path,
            "restoreRootPath": action.restore_root_path,
            "lastModifiedAt": file.last_modified_at,
            "expectedHash": file.hash,
            "action": "skip",
        });
        if action.action != "skip-identical" {
            let path = temp.join(&file.hash);
            if !path.exists() {
                store.get_file(game, &file.hash, file.size_bytes, &path)?;
            }
            target["action"] = json!("restore");
            target["tempPath"] = json!(path);
        }
        replacements.push(target);
    }
    let count = replacements.len();
    let result = crate::block_on(replace_restore_targets(restore_plan::native(replacements)?))?;
    if result.restored_files.len() + result.skipped_files.len() != count {
        for failure in &result.metadata_failures {
            log::error!("[Saves] {}: {}", failure.path, failure.reason);
        }
        return fail("local_saves_restore_failed");
    }
    remove_newer(ctx, game, context, snapshot, &plan, &settings)?;
    if !result.restored_files.is_empty() {
        crate::emulator::finalize_restore(context.game.as_ref(), &plan.actions);
    }
    restore::register_restored_custom_paths(ctx, game, &plan.actions, &context.path_context)?;
    Ok(left_out)
}

/// Saves that didn't exist when the snapshot was taken go (they are in the
/// snapshot made before the restore). Only where the snapshot looked.
fn remove_newer(
    ctx: &Ctx,
    game: &GameId,
    context: &GameContext,
    snapshot: &Snapshot,
    plan: &restore_plan::RestorePlan,
    settings: &Settings,
) -> Result<()> {
    let now = scan(ctx, game, context, settings)?;
    let excluded_then = patterns(&snapshot.exclude)?;
    let listed: HashSet<String> = snapshot.files.iter().map(|f| f.file_key()).collect();
    let written: HashSet<String> = plan
        .actions
        .iter()
        .map(|a| a.target_path.replace('\\', "/").to_lowercase())
        .collect();
    let newer: Vec<String> = now
        .files
        .iter()
        .filter(|f| !listed.contains(&f.file_key()))
        .filter(|f| !written.contains(&f.absolute_path.replace('\\', "/").to_lowercase()))
        .filter(|f| snapshot.scanned.contains(&f.raw_path))
        .filter(|f| snapshot.settings_files || !is_settings_file(f, &now.settings_rules))
        .filter(|f| !excluded_then.is_match(&f.relative_path))
        .map(|f| f.file_key())
        .collect();
    restore::delete_local_targets(&now.local, &newer, None, Vec::new())?;
    Ok(())
}

// ---- before a launch ----

/// One of the saves to continue from.
#[derive(Clone, Debug, PartialEq)]
pub struct Side {
    /// None: the saves on this PC.
    pub id: Option<String>,
    pub device_name: String,
    /// When they were last written, or the snapshot was made.
    pub at: String,
    pub files: usize,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Launch {
    /// Nothing to do, or it is done.
    Ready,
    /// Played on two PCs apart: the user picks.
    Choose(Vec<Side>),
    /// The saves are gone from this PC (a deleted prefix); the newest
    /// snapshot.
    Missing(Side),
    /// A newer snapshot isn't here completely.
    Arriving(Side),
}

fn side(snapshot: &Snapshot) -> Side {
    Side {
        id: Some(snapshot.id.clone()),
        device_name: snapshot.device_name.clone(),
        at: snapshot.created_at.clone(),
        files: snapshot.files.len(),
        size: snapshot.size(),
    }
}

fn launch_context(
    ctx: &Ctx,
    game: &GameId,
    executable: &str,
    prepared: &PreparedPrefix,
) -> Result<GameContext> {
    context::game_context(
        ctx,
        game,
        Some(&Overrides {
            executable_path: Some(executable.to_string()),
            wine_prefix_path: prepared.wine_prefix_path.clone().map(Some),
            prefix_generation_override: prepared.generation_override.clone(),
        }),
    )
}

/// Whether [`before_launch`] has anything to look at (a prefix is only
/// prepared for it then).
pub fn has_snapshots(ctx: &Ctx, game: &GameId) -> bool {
    !settings(ctx).game(game).off && list(ctx, game).is_ok_and(|l| !l.is_empty())
}

/// Brings in what another PC saved since. An error means the launch goes on
/// without it.
pub fn before_launch(
    ctx: &Ctx,
    game: &GameId,
    executable: &str,
    prepared: &PreparedPrefix,
) -> Result<Launch> {
    let _work = lock(&WORK);
    let settings = settings(ctx);
    let state = settings.game(game);
    if state.off || !prepared.ready_for_restore {
        return Ok(Launch::Ready);
    }
    let Some(store) = open(ctx)? else {
        return Ok(Launch::Ready);
    };
    let entries = store.list(game)?.entries;
    let heads = store::heads(&entries);
    if heads.is_empty() {
        return Ok(Launch::Ready);
    }
    let new: Vec<&Snapshot> = heads
        .iter()
        .filter(|e| !e.snapshot.is_in(&state.seen))
        .map(|e| &e.snapshot)
        .collect();
    if let Some(arriving) = heads
        .iter()
        .find(|e| !e.complete && !e.snapshot.is_in(&state.seen))
    {
        return Ok(Launch::Arriving(side(&arriving.snapshot)));
    }
    let context = launch_context(ctx, game, executable, prepared)?;
    let here = scan(ctx, game, &context, &settings)?;
    if new.is_empty() {
        let newest = heads
            .iter()
            .find(|e| e.complete && !e.snapshot.files.is_empty());
        return Ok(match newest {
            Some(newest) if here.files.is_empty() && !state.fresh => {
                Launch::Missing(side(&newest.snapshot))
            }
            _ => Launch::Ready,
        });
    }
    if new.iter().all(|s| s.hash == here.hash) {
        update_game(ctx, game, |g| {
            new.iter().for_each(|s| store::merge(&mut g.seen, &s.seen));
            g.hash = Some(here.hash);
        })?;
        return Ok(Launch::Ready);
    }
    let untouched = here.files.is_empty() || state.hash.as_ref() == Some(&here.hash);
    if let ([only], true) = (new.as_slice(), untouched) {
        let after_ours = state
            .seen
            .iter()
            .all(|(device, n)| only.seen.get(device).is_some_and(|m| m >= n));
        if after_ours {
            restore_with(ctx, &store, game, &context, &only.id)?;
            return Ok(Launch::Ready);
        }
    }
    let mut sides: Vec<Side> = new.iter().map(|s| side(s)).collect();
    if !here.files.is_empty() {
        sides.insert(
            0,
            Side {
                id: None,
                device_name: settings.device_name.clone(),
                at: here
                    .files
                    .iter()
                    .map(|f| f.last_modified_at.clone())
                    .max()
                    .unwrap_or_default(),
                files: here.files.len(),
                size: here.files.iter().map(|f| f.size_bytes).sum(),
            },
        );
    }
    Ok(Launch::Choose(sides))
}

/// The answer to [`Launch::Choose`] or [`Launch::Missing`]: the snapshot to
/// continue from, or None for what is on this PC. The other saves stay as
/// snapshots, and no PC asks about them again.
pub fn choose(
    ctx: &Ctx,
    game: &GameId,
    executable: &str,
    prepared: &PreparedPrefix,
    id: Option<&str>,
) -> Result<()> {
    let _work = lock(&WORK);
    let store = require(ctx)?;
    let context = launch_context(ctx, game, executable, prepared)?;
    let entries = store.list(game)?.entries;
    if let Some(id) = id {
        restore_with(ctx, &store, game, &context, id)?;
    }
    update_game(ctx, game, |g| {
        for head in store::heads(&entries) {
            store::merge(&mut g.seen, &head.snapshot.seen);
        }
        g.fresh = id.is_none();
    })?;
    // with several heads this adds the one that replaces them all
    take_with(ctx, &store, game, &context, Kind::Automatic, None, None)?;
    Ok(())
}

#[cfg(test)]
mod tests;

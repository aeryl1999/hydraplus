//! The save folder: what is in it and how it is written. It is made to be
//! shared by Syncthing or the like, so no file in it is ever written twice
//! by two PCs:
//!
//! ```text
//! hydraplus-saves.json            marks the folder
//! <shop>-<object id>/
//!   snapshots/<id>.json           one per snapshot, never changed
//!   notes/<id>.json               the user's note and "keep"
//!   files/<sha256>.zst            each save file once, however many
//!                                 snapshots have it
//! ```
//!
//! The files may arrive in any order. A snapshot counts once every file it
//! lists is there; the files' hashes are checked when they are taken out.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{fail, Error, Result};
use crate::model::{GameId, SnapshotFile, SnapshotVariant};

const MARKER: &str = "hydraplus-saves.json";
const FORMAT: u32 = 1;
/// Syncthing never sends files whose name starts like its own temporary ones.
const TEMP_PREFIX: &str = ".syncthing.hydraplus-";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// Taken by itself. The only kind that is ever pruned.
    Automatic,
    Manual,
    /// What a restore was about to replace.
    BeforeRestore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Cause {
    Closed,
    Interval,
    Scan,
}

/// How far each PC's snapshots are taken into account: device id to the
/// number of its last one. A snapshot replaces every snapshot in its `seen`;
/// two that aren't in each other's were played apart.
pub type Seen = BTreeMap<String, u64>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub format: u32,
    pub id: String,
    pub created_at: String,
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<Cause>,
    /// `BeforeRestore`: when the restored snapshot was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restoring: Option<String>,
    pub device: String,
    pub device_name: String,
    /// This one's own number is in it too.
    pub seen: Seen,
    pub shop: String,
    pub object_id: String,
    pub title: String,
    pub hash: String,
    /// The locations that were searched completely: a file of one of them
    /// that isn't in `files` didn't exist.
    pub scanned: Vec<String>,
    /// Settings files were included.
    pub settings_files: bool,
    /// Patterns left out.
    pub exclude: Vec<String>,
    pub variants: Vec<SnapshotVariant>,
    pub files: Vec<SnapshotFile>,
}

impl Snapshot {
    pub fn size(&self) -> u64 {
        self.files
            .iter()
            .fold(0, |n, f| n.saturating_add(f.size_bytes))
    }

    pub fn number(&self) -> u64 {
        self.seen.get(&self.device).copied().unwrap_or(0)
    }

    pub fn is_in(&self, seen: &Seen) -> bool {
        seen.get(&self.device).is_some_and(|n| *n >= self.number())
    }
}

pub fn merge(into: &mut Seen, other: &Seen) {
    for (device, number) in other {
        let mine = into.entry(device.clone()).or_insert(0);
        *mine = (*mine).max(*number);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Note {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub keep: bool,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub snapshot: Snapshot,
    pub note: Note,
    /// Every file it lists has arrived.
    pub complete: bool,
}

impl Entry {
    pub fn prunable(&self) -> bool {
        self.snapshot.kind == Kind::Automatic && !self.note.keep
    }
}

/// The snapshots no other one replaces.
pub fn heads(entries: &[Entry]) -> Vec<&Entry> {
    entries
        .iter()
        .filter(|e| {
            !entries
                .iter()
                .any(|o| o.snapshot.id != e.snapshot.id && e.snapshot.is_in(&o.snapshot.seen))
        })
        .collect()
}

pub struct Listing {
    /// Newest first.
    pub entries: Vec<Entry>,
    /// A snapshot couldn't be read, so which files are in use is unknown.
    unreadable: bool,
}

fn io_error(what: &str, path: &Path, error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::StorageFull {
        return Error::new("local_saves_disk_full");
    }
    Error::new(format!(
        "local_saves_io: {what} {}: {error}",
        path.display()
    ))
}

fn valid_id(id: &str) -> bool {
    id.len() <= 64
        && !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(dir) = path.parent().and_then(|p| fs::File::open(p).ok()) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Written beside `path`, then moved over it: never half there.
fn write_with(path: &Path, write: impl FnOnce(&mut fs::File) -> Result<()>) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| io_error("create", dir, e))?;
    let temp = dir.join(format!("{TEMP_PREFIX}{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        let mut file = fs::File::create(&temp).map_err(|e| io_error("write", path, e))?;
        write(&mut file)?;
        file.sync_all().map_err(|e| io_error("write", path, e))?;
        drop(file);
        fs::rename(&temp, path).map_err(|e| io_error("write", path, e))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    } else {
        sync_parent(path);
    }
    result
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| Error::new(e.to_string()))?;
    write_with(path, |file| {
        file.write_all(&bytes)
            .map_err(|e| io_error("write", path, e))
    })
}

fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_error("remove", path, e)),
        _ => Ok(()),
    }
}

/// `inner` copying what passes through into a hash.
struct Hashing<R> {
    inner: R,
    hasher: Sha256,
    size: u64,
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buffer)?;
        self.hasher.update(&buffer[..n]);
        self.size += n as u64;
        Ok(n)
    }
}

impl<R> Hashing<R> {
    fn new(inner: R) -> Self {
        Hashing {
            inner,
            hasher: Sha256::new(),
            size: 0,
        }
    }

    fn is(self, hash: &str, size: u64) -> bool {
        self.size == size && format!("{:x}", self.hasher.finalize()) == hash
    }
}

/// A save folder that is there.
#[derive(Clone, Debug)]
pub struct Store(PathBuf);

impl Store {
    /// A new save folder. An empty one may exist already.
    pub fn create(root: &Path) -> Result<Store> {
        if root.join(MARKER).exists() {
            return Store::open(root);
        }
        if fs::read_dir(root).is_ok_and(|mut d| d.next().is_some()) {
            return fail("local_saves_folder_not_empty");
        }
        write_json(&root.join(MARKER), &serde_json::json!({ "format": FORMAT }))?;
        Ok(Store(root.to_path_buf()))
    }

    /// Never makes one: an unplugged drive must not turn into an empty folder.
    pub fn open(root: &Path) -> Result<Store> {
        let Ok(marker) = fs::read(root.join(MARKER)) else {
            return fail(if root.is_dir() {
                "local_saves_not_a_save_folder"
            } else {
                "local_saves_folder_missing"
            });
        };
        let format = serde_json::from_slice::<serde_json::Value>(&marker)
            .ok()
            .and_then(|m| m.get("format").and_then(|f| f.as_u64()));
        match format {
            Some(1) => Ok(Store(root.to_path_buf())),
            Some(_) => fail("local_saves_newer_format"),
            None => fail("local_saves_not_a_save_folder"),
        }
    }

    pub fn game_dir(&self, game: &GameId) -> PathBuf {
        let mut name = String::new();
        for byte in format!("{}-{}", game.shop, game.object_id).bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
                name.push(byte as char);
            } else {
                name.push_str(&format!("%{byte:02X}"));
            }
        }
        self.0.join(name)
    }

    fn list_path(&self, game: &GameId, id: &str) -> PathBuf {
        self.game_dir(game)
            .join("snapshots")
            .join(format!("{id}.json"))
    }

    fn note_path(&self, game: &GameId, id: &str) -> PathBuf {
        self.game_dir(game).join("notes").join(format!("{id}.json"))
    }

    fn file_path(&self, game: &GameId, hash: &str) -> PathBuf {
        self.game_dir(game)
            .join("files")
            .join(format!("{hash}.zst"))
    }

    // Reads every list each time; keep an index in memory when a game
    // has thousands of snapshots.
    pub fn list(&self, game: &GameId) -> Result<Listing> {
        let mut listing = Listing {
            entries: Vec::new(),
            unreadable: false,
        };
        let dir = self.game_dir(game).join("snapshots");
        let names = match fs::read_dir(&dir) {
            Ok(names) => names,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(listing),
            Err(e) => return Err(io_error("read", &dir, e)),
        };
        let files = self.file_names(game)?;
        for name in names {
            let path = name.map_err(|e| io_error("read", &dir, e))?.path();
            // a temporary file, or a copy Syncthing made of a conflict
            let Some(id) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".json"))
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            let read = fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Snapshot>(&b).map_err(|e| e.to_string()));
            let snapshot = match read {
                Ok(s)
                    if s.format == FORMAT
                        && s.id == id
                        && s.shop == game.shop
                        && s.object_id == game.object_id
                        && s.number() > 0
                        && s.files.iter().all(|f| valid_hash(&f.hash)) =>
                {
                    s
                }
                other => {
                    log::warn!(
                        "[Saves] Ignored the snapshot {}: {}",
                        path.display(),
                        other.err().unwrap_or_else(|| "not valid here".into())
                    );
                    listing.unreadable = true;
                    continue;
                }
            };
            let complete = snapshot.files.iter().all(|f| files.contains(&f.hash));
            let note = fs::read(self.note_path(game, id))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            listing.entries.push(Entry {
                snapshot,
                note,
                complete,
            });
        }
        // the ids start with the time
        listing
            .entries
            .sort_by(|a, b| b.snapshot.id.cmp(&a.snapshot.id));
        Ok(listing)
    }

    fn file_names(&self, game: &GameId) -> Result<HashSet<String>> {
        let dir = self.game_dir(game).join("files");
        match fs::read_dir(&dir) {
            Ok(names) => Ok(names
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().into_string().ok()?;
                    let hash = name.strip_suffix(".zst")?;
                    valid_hash(hash).then(|| hash.to_string())
                })
                .collect()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(HashSet::new()),
            Err(e) => Err(io_error("read", &dir, e)),
        }
    }

    /// What the game takes on the disk.
    pub fn disk_size(&self, game: &GameId) -> u64 {
        fs::read_dir(self.game_dir(game).join("files"))
            .map(|d| {
                d.flatten()
                    .filter_map(|e| e.metadata().ok())
                    .map(|m| m.len())
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Copies a save file in. `false`: it is no longer what was hashed.
    pub fn put_file(&self, game: &GameId, source: &Path, hash: &str, size: u64) -> Result<bool> {
        let path = self.file_path(game, hash);
        if path.exists() {
            return Ok(true);
        }
        let Ok(file) = fs::File::open(source) else {
            return Ok(false);
        };
        let mut reader = Hashing::new(file);
        let result = write_with(&path, |out| {
            zstd::stream::copy_encode(&mut reader, out, 3)
                .map_err(|e| io_error("write", &path, e))?;
            if reader.is(hash, size) {
                Ok(())
            } else {
                fail("changed")
            }
        });
        match result {
            Err(e) if e.is("changed") => Ok(false),
            other => other.map(|()| true),
        }
    }

    /// Takes a save file out, checked against its hash.
    pub fn get_file(&self, game: &GameId, hash: &str, size: u64, target: &Path) -> Result<()> {
        let path = self.file_path(game, hash);
        let source = fs::File::open(&path).map_err(|e| io_error("read", &path, e))?;
        let decoder =
            zstd::stream::read::Decoder::new(source).map_err(|e| io_error("read", &path, e))?;
        // one byte more than it should have, so a longer one is noticed
        let mut reader = Hashing::new(decoder.take(size.saturating_add(1)));
        let mut out = fs::File::create(target).map_err(|e| io_error("write", target, e))?;
        let copied = io::copy(&mut reader, &mut out);
        if matches!(&copied, Err(e) if e.kind() == io::ErrorKind::StorageFull) {
            return fail("local_saves_disk_full");
        }
        if copied.is_err() || !reader.is(hash, size) {
            return fail(format!("local_saves_file_damaged: {}", path.display()));
        }
        Ok(())
    }

    pub fn put_snapshot(&self, game: &GameId, snapshot: &Snapshot) -> Result<()> {
        write_json(&self.list_path(game, &snapshot.id), snapshot)
    }

    pub fn put_note(&self, game: &GameId, id: &str, note: &Note) -> Result<()> {
        if !valid_id(id) {
            return fail("local_saves_snapshot_missing");
        }
        let path = self.note_path(game, id);
        if *note == Note::default() {
            return remove(&path);
        }
        write_json(&path, note)
    }

    /// Removes snapshots, and the files only they had. With other PCs in the
    /// folder a file waits until it was unused for `UNUSED_DAYS`: a snapshot
    /// that needs it may still be on its way. `unused` remembers since when.
    pub fn remove(
        &self,
        game: &GameId,
        ids: &[String],
        device: &str,
        unused: &mut BTreeMap<String, i64>,
        now: i64,
    ) -> Result<()> {
        let before = self.list(game)?;
        let (gone, left): (Vec<&Entry>, Vec<&Entry>) = before
            .entries
            .iter()
            .partition(|e| ids.contains(&e.snapshot.id));
        for entry in &gone {
            remove(&self.list_path(game, &entry.snapshot.id))?;
            remove(&self.note_path(game, &entry.snapshot.id))?;
        }
        if before.unreadable {
            return Ok(());
        }
        let hashes = |entries: &[&Entry]| -> HashSet<String> {
            entries
                .iter()
                .flat_map(|e| e.snapshot.files.iter().map(|f| f.hash.clone()))
                .collect()
        };
        let used = hashes(&left);
        let just_freed = hashes(&gone);
        let alone = before.entries.iter().all(|e| e.snapshot.device == device);
        let prefix = format!("{}/", game.level_key());
        let present = self.file_names(game)?;
        unused.retain(|key, _| {
            key.strip_prefix(&prefix)
                .is_none_or(|hash| present.contains(hash) && !used.contains(hash))
        });
        for hash in present.difference(&used) {
            let key = format!("{prefix}{hash}");
            let since = *unused.entry(key.clone()).or_insert(now);
            if (alone && just_freed.contains(hash)) || now - since > UNUSED_DAYS * 86_400 {
                remove(&self.file_path(game, hash))?;
                unused.remove(&key);
            }
        }
        Ok(())
    }
}

const UNUSED_DAYS: i64 = 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Period {
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

impl Period {
    pub const ALL: [Period; 5] = [
        Period::Hourly,
        Period::Daily,
        Period::Weekly,
        Period::Monthly,
        Period::Yearly,
    ];

    fn of<Tz: TimeZone>(self, time: &DateTime<Tz>) -> (i32, u32, u32) {
        let day = (time.year(), time.ordinal());
        match self {
            Period::Hourly => (day.0, day.1, time.hour()),
            Period::Daily => (day.0, day.1, 0),
            Period::Weekly => (time.iso_week().year(), time.iso_week().week(), 0),
            Period::Monthly => (day.0, time.month(), 0),
            Period::Yearly => (day.0, 0, 0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keep {
    pub recent: u32,
    pub periods: [u32; 5],
}

impl Keep {
    pub const ALL: Keep = Keep {
        recent: 0,
        periods: [0; 5],
    };
    pub const LESS: Keep = Keep {
        recent: 5,
        periods: [0, 3, 2, 3, 0],
    };
    pub const STANDARD: Keep = Keep {
        recent: 10,
        periods: [10, 7, 4, 12, 3],
    };
    pub const MORE: Keep = Keep {
        recent: 20,
        periods: [24, 30, 12, 24, 10],
    };

    pub fn most(&self) -> Option<u32> {
        (self.recent != 0).then(|| {
            self.periods
                .iter()
                .fold(self.recent, |n, p| n.saturating_add(*p))
        })
    }
}

pub fn kept<Tz: TimeZone>(
    entries: &[Entry],
    device: &str,
    keep: &Keep,
    zone: &Tz,
) -> HashMap<String, Option<Period>> {
    let own = timed(entries, device, zone);
    let mut kept: HashMap<String, Option<Period>> = own
        .iter()
        .take(keep.recent as usize)
        .map(|(id, _)| (id.to_string(), None))
        .collect();
    for (period, most) in Period::ALL.into_iter().zip(keep.periods) {
        let mut have = HashSet::new();
        for (id, time) in &own {
            if have.len() >= most as usize {
                break;
            }
            if have.insert(period.of(time)) {
                kept.entry(id.to_string())
                    .and_modify(|why| *why = why.map(|_| period))
                    .or_insert(Some(period));
            }
        }
    }
    kept
}

fn timed<'a, Tz: TimeZone>(
    entries: &'a [Entry],
    device: &str,
    zone: &Tz,
) -> Vec<(&'a str, DateTime<Tz>)> {
    let mut own: Vec<_> = entries
        .iter()
        .filter(|e| e.prunable() && e.snapshot.device == device)
        .filter_map(|e| {
            let time = DateTime::parse_from_rfc3339(&e.snapshot.created_at).ok()?;
            Some((e.snapshot.id.as_str(), time.with_timezone(zone)))
        })
        .collect();
    own.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(a.0)));
    own
}

pub fn over_limit<Tz: TimeZone>(
    entries: &[Entry],
    device: &str,
    keep: &Keep,
    zone: &Tz,
) -> Vec<String> {
    if keep.recent == 0 {
        return Vec::new();
    }
    let kept = kept(entries, device, keep, zone);
    let heads: HashSet<&str> = heads(entries)
        .into_iter()
        .map(|e| e.snapshot.id.as_str())
        .collect();
    timed(entries, device, zone)
        .into_iter()
        .map(|(id, _)| id)
        .filter(|id| !kept.contains_key(*id) && !heads.contains(id))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> GameId {
        GameId::new("steam", "1245620")
    }

    fn folder() -> (PathBuf, Store) {
        let root = std::env::temp_dir().join(format!("hydraplus-store-{}", uuid::Uuid::new_v4()));
        (root.clone(), Store::create(&root).unwrap())
    }

    fn seen(numbers: &[(&str, u64)]) -> Seen {
        numbers.iter().map(|(d, n)| (d.to_string(), *n)).collect()
    }

    fn file(store: &Store, content: &str) -> SnapshotFile {
        let source = std::env::temp_dir().join(format!("hydraplus-{}", uuid::Uuid::new_v4()));
        fs::write(&source, content).unwrap();
        let hash = crate::util::sha256_hex(content);
        assert!(store
            .put_file(&game(), &source, &hash, content.len() as u64)
            .unwrap());
        fs::remove_file(source).unwrap();
        SnapshotFile {
            variant_id: "default".into(),
            raw_path: "<winAppData>/Game".into(),
            relative_path: "save.dat".into(),
            hash,
            size_bytes: content.len() as u64,
            last_modified_at: "2026-12-29T10:00:00.000Z".into(),
            state_metadata: None,
        }
    }

    fn add(store: &Store, id: &str, device: &str, seen_: Seen, kind: Kind, content: &str) {
        let files = vec![file(store, content)];
        let snapshot = Snapshot {
            format: FORMAT,
            id: id.into(),
            created_at: format!("2026-12-29T10:{:0>2}:00.000Z", id),
            kind,
            cause: None,
            restoring: None,
            device: device.into(),
            device_name: device.into(),
            seen: seen_,
            shop: "steam".into(),
            object_id: "1245620".into(),
            title: "Elden Ring".into(),
            hash: crate::util::sha256_hex(content),
            scanned: vec![],
            settings_files: false,
            exclude: vec![],
            variants: vec![],
            files,
        };
        store.put_snapshot(&game(), &snapshot).unwrap();
    }

    fn ids(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.snapshot.id.as_str()).collect()
    }

    fn over(entries: &[Entry], recent: u32) -> Vec<String> {
        let keep = Keep {
            recent,
            periods: [0; 5],
        };
        over_limit(entries, "a", &keep, &chrono::Utc)
    }

    fn files_in(store: &Store) -> usize {
        store.file_names(&game()).unwrap().len()
    }

    #[test]
    fn a_save_file_is_kept_once_and_comes_back_the_same() {
        let (root, store) = folder();
        add(&store, "1", "a", seen(&[("a", 1)]), Kind::Automatic, "same");
        add(&store, "2", "a", seen(&[("a", 2)]), Kind::Automatic, "same");
        assert_eq!(files_in(&store), 1);
        let out = root.join("out");
        let hash = crate::util::sha256_hex("same");
        store.get_file(&game(), &hash, 4, &out).unwrap();
        assert_eq!(fs::read(&out).unwrap(), b"same");
        // a damaged or swapped file isn't handed out
        fs::write(
            store.file_path(&game(), &hash),
            zstd::encode_all(&b"evil"[..], 3).unwrap(),
        )
        .unwrap();
        assert!(store.get_file(&game(), &hash, 4, &out).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_that_changed_since_it_was_hashed_is_refused() {
        let (root, store) = folder();
        let source = root.join("save.dat");
        fs::write(&source, "newer").unwrap();
        let hash = crate::util::sha256_hex("older");
        assert!(!store.put_file(&game(), &source, &hash, 5).unwrap());
        assert_eq!(files_in(&store), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_snapshot_counts_once_its_files_arrived() {
        let (root, store) = folder();
        add(&store, "1", "a", seen(&[("a", 1)]), Kind::Automatic, "x");
        let path = store.file_path(&game(), &crate::util::sha256_hex("x"));
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(!store.list(&game()).unwrap().entries[0].complete);
        fs::write(&path, bytes).unwrap();
        assert!(store.list(&game()).unwrap().entries[0].complete);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_automatic_snapshots_over_the_limit_go() {
        let (root, store) = folder();
        for n in 1..=5u64 {
            let kind = if n == 2 {
                Kind::Manual
            } else {
                Kind::Automatic
            };
            add(
                &store,
                &n.to_string(),
                "a",
                seen(&[("a", n)]),
                kind,
                &format!("{n}"),
            );
        }
        let keep = Note {
            text: "before the boss".into(),
            keep: true,
        };
        store.put_note(&game(), "1", &keep).unwrap();
        let entries = store.list(&game()).unwrap().entries;
        // 3, 4 and 5 count; 1 is kept and 2 is manual
        assert_eq!(over(&entries, 2), ["3"]);
        assert_eq!(over(&entries, 1), ["4", "3"]);
        assert!(over(&entries, 0).is_empty());
        let mut unused = BTreeMap::new();
        store
            .remove(&game(), &["3".into()], "a", &mut unused, 0)
            .unwrap();
        let entries = store.list(&game()).unwrap().entries;
        assert_eq!(ids(&entries), ["5", "4", "2", "1"]);
        assert_eq!(entries[3].note, keep);
        assert_eq!(files_in(&store), 4);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saves_played_apart_are_both_heads_and_neither_is_pruned() {
        let (root, store) = folder();
        add(&store, "1", "a", seen(&[("a", 1)]), Kind::Automatic, "1");
        add(
            &store,
            "2",
            "deck",
            seen(&[("a", 1), ("deck", 1)]),
            Kind::Automatic,
            "2",
        );
        for n in 2..=4u64 {
            add(
                &store,
                &(n + 1).to_string(),
                "a",
                seen(&[("a", n)]),
                Kind::Automatic,
                &format!("a{n}"),
            );
        }
        let entries = store.list(&game()).unwrap().entries;
        assert_eq!(
            heads(&entries)
                .iter()
                .map(|e| e.snapshot.id.as_str())
                .collect::<Vec<_>>(),
            ["5", "2"]
        );
        assert_eq!(over(&entries, 1), ["4", "3", "1"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_another_pc_may_need_waits() {
        let (root, store) = folder();
        add(&store, "1", "a", seen(&[("a", 1)]), Kind::Automatic, "1");
        add(
            &store,
            "2",
            "deck",
            seen(&[("a", 1), ("deck", 1)]),
            Kind::Automatic,
            "2",
        );
        let mut unused = BTreeMap::new();
        store
            .remove(&game(), &["1".into()], "a", &mut unused, 0)
            .unwrap();
        assert_eq!(files_in(&store), 2);
        // the snapshot that needs it arrives: it stays for good
        add(
            &store,
            "3",
            "deck",
            seen(&[("a", 1), ("deck", 2)]),
            Kind::Automatic,
            "1",
        );
        store
            .remove(&game(), &[], "a", &mut unused, 15 * 86_400)
            .unwrap();
        assert_eq!(files_in(&store), 2);
        assert!(unused.is_empty());
        // unused again, and for long enough
        store
            .remove(&game(), &["3".into()], "a", &mut unused, 20 * 86_400)
            .unwrap();
        assert_eq!(files_in(&store), 2);
        store
            .remove(&game(), &[], "a", &mut unused, 35 * 86_400)
            .unwrap();
        assert_eq!(files_in(&store), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unreadable_snapshot_keeps_every_file() {
        let (root, store) = folder();
        add(&store, "1", "a", seen(&[("a", 1)]), Kind::Automatic, "1");
        fs::write(store.list_path(&game(), "2"), "{").unwrap();
        store
            .remove(&game(), &["1".into()], "a", &mut BTreeMap::new(), 0)
            .unwrap();
        assert_eq!(files_in(&store), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_missing_folder_is_not_made_again() {
        let (root, _) = folder();
        assert!(Store::create(&root).is_ok(), "opening it again is fine");
        fs::remove_dir_all(&root).unwrap();
        assert!(Store::open(&root)
            .unwrap_err()
            .is("local_saves_folder_missing"));
        assert!(!root.exists());
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("holiday.jpg"), "").unwrap();
        assert!(Store::create(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn names_stay_inside_the_folder() {
        let store = Store(PathBuf::from("/saves"));
        assert_eq!(
            store.game_dir(&GameId::new("custom", "../../etc")),
            Path::new("/saves/custom-%2E%2E%2F%2E%2E%2Fetc")
        );
        assert!(!valid_id("../x"));
    }
}

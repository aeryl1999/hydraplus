//! What Hydra's patches to rusty-leveldb (third_party/rusty-leveldb) fix. Each
//! test fails on the published 4.0.2: to see that, run this file against it
//! without the parts marked PATCHED, which use API only the patches add.

use std::cell::{Cell, RefCell};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rusty_leveldb::env::{Env, FileLock, Logger, RandomAccess};
use rusty_leveldb::{DB, FilterPolicy, LdbIterator, Options, PosixDiskEnv, Result, StatusCode};

/// An empty database folder of this test's own.
fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("hydra-leveldb-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// Small memtables, so that a test can make tables.
fn options() -> Options {
    Options {
        write_buffer_size: 4 << 10,
        ..Options::default()
    }
}

fn files(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == extension))
        .collect();
    found.sort();
    found
}

fn table_bytes(dir: &Path) -> u64 {
    files(dir, "ldb")
        .iter()
        .map(|p| fs::metadata(p).unwrap().len())
        .sum()
}

#[test]
fn a_past_scan_does_not_stop_compaction_dropping_old_values() {
    let dir = folder("snapshot");
    let mut db = DB::open(&dir, options()).unwrap();
    db.put(b"key", &[0; 1024]).unwrap();
    // every iterator takes a snapshot and releases it
    db.new_iter().unwrap().advance();
    for i in 0..200u8 {
        db.put(b"key", &[i; 1024]).unwrap();
    }
    db.compact_range(b"a", b"z").unwrap();
    db.close().unwrap();
    assert!(
        table_bytes(&dir) < 20 << 10,
        "{} bytes of tables for one 1 KiB value",
        table_bytes(&dir)
    );
}

/// A bloom filter's false positive, every time.
struct MayMatch;

impl FilterPolicy for MayMatch {
    fn name(&self) -> &'static str {
        "test.MayMatch"
    }
    fn create_filter(&self, _: &[u8], _: &[usize]) -> Vec<u8> {
        vec![0]
    }
    fn key_may_match(&self, _: &[u8], _: &[u8]) -> bool {
        true
    }
}

#[test]
fn a_later_keys_tombstone_does_not_hide_a_deeper_value() {
    let dir = folder("tombstone");
    let mut db = DB::open(
        &dir,
        Options {
            filter_policy: Rc::new(Box::new(MayMatch)),
            ..options()
        },
    )
    .unwrap();
    db.put(b"b", b"kept").unwrap();
    db.compact_range(b"a", b"z").unwrap();
    // a newer table from "0" to "c" that doesn't hold "b"
    db.put(b"a", b"1").unwrap();
    db.delete(b"c").unwrap();
    db.put(b"0", &[0; 8 << 10]).unwrap();
    db.put(b"0", b"0").unwrap();
    assert_eq!(db.get(b"b").as_deref(), Some(&b"kept"[..]));
}

/// The disk, where creating a table fails once `left` have been created, and
/// which notes what it was asked to sync.
struct TestDisk {
    disk: PosixDiskEnv,
    left: Rc<Cell<usize>>,
    synced: Rc<RefCell<Vec<PathBuf>>>,
}

type Synced = Rc<RefCell<Vec<PathBuf>>>;

/// An empty `TestDisk` with room for everything, and the options that use it.
fn test_disk() -> (Options, Rc<Cell<usize>>, Synced) {
    let left = Rc::new(Cell::new(usize::MAX));
    let synced = Rc::new(RefCell::new(Vec::new()));
    let disk: Box<dyn Env> = Box::new(TestDisk {
        disk: PosixDiskEnv::new(),
        left: left.clone(),
        synced: synced.clone(),
    });
    let options = Options {
        env: Rc::new(disk),
        ..options()
    };
    (options, left, synced)
}

impl Env for TestDisk {
    // PATCHED: sync
    fn sync(&self, p: &Path) -> Result<()> {
        self.synced.borrow_mut().push(p.to_path_buf());
        self.disk.sync(p)
    }
    // PATCHED end
    fn open_writable_file(&self, path: &Path) -> Result<Box<dyn Write>> {
        if path.extension().is_some_and(|e| e == "ldb") {
            let Some(left) = self.left.get().checked_sub(1) else {
                return Err(io::Error::other("no space").into());
            };
            self.left.set(left);
        }
        self.disk.open_writable_file(path)
    }
    fn open_sequential_file(&self, p: &Path) -> Result<Box<dyn Read>> {
        self.disk.open_sequential_file(p)
    }
    fn open_random_access_file(&self, p: &Path) -> Result<Box<dyn RandomAccess>> {
        self.disk.open_random_access_file(p)
    }
    fn open_appendable_file(&self, p: &Path) -> Result<Box<dyn Write>> {
        self.disk.open_appendable_file(p)
    }
    fn exists(&self, p: &Path) -> Result<bool> {
        self.disk.exists(p)
    }
    fn children(&self, p: &Path) -> Result<Vec<PathBuf>> {
        self.disk.children(p)
    }
    fn size_of(&self, p: &Path) -> Result<usize> {
        self.disk.size_of(p)
    }
    fn delete(&self, p: &Path) -> Result<()> {
        self.disk.delete(p)
    }
    fn mkdir(&self, p: &Path) -> Result<()> {
        self.disk.mkdir(p)
    }
    fn rmdir(&self, p: &Path) -> Result<()> {
        self.disk.rmdir(p)
    }
    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.disk.rename(from, to)
    }
    fn lock(&self, p: &Path) -> Result<FileLock> {
        self.disk.lock(p)
    }
    fn unlock(&self, l: FileLock) -> Result<()> {
        self.disk.unlock(l)
    }
    fn new_logger(&self, p: &Path) -> Result<Logger> {
        self.disk.new_logger(p)
    }
    fn micros(&self) -> u64 {
        self.disk.micros()
    }
    fn sleep_for(&self, micros: u32) {
        self.disk.sleep_for(micros)
    }
}

#[test]
fn a_failed_compaction_loses_nothing() {
    let dir = folder("failed-compaction");
    let (options, left, _) = test_disk();
    let mut db = DB::open(&dir, options).unwrap();
    // two tables with the same keys, so that compacting them must write one
    for round in [1u8, 2] {
        for key in 0..8u8 {
            db.put(&[b'k', key], &[round; 1024]).unwrap();
        }
    }
    // the memtable's table is written, the compaction's isn't
    left.set(1);
    let _ = db.compact_range(b"a", b"z");
    for key in 0..8u8 {
        assert_eq!(db.get(&[b'k', key]).as_deref(), Some(&[2; 1024][..]));
    }
}

/// A database with one value in a table, closed.
fn one_table(name: &str) -> PathBuf {
    let dir = folder(name);
    let mut db = DB::open(&dir, options()).unwrap();
    db.put(b"key", b"value").unwrap();
    db.compact_range(b"a", b"z").unwrap();
    db.close().unwrap();
    dir
}

fn open_error(dir: &Path) -> Option<StatusCode> {
    DB::open(dir, options()).err().map(|e| e.code)
}

#[test]
fn a_zero_filled_table_is_corruption_not_a_panic() {
    let dir = one_table("zeroed-table");
    for table in files(&dir, "ldb") {
        let len = fs::metadata(&table).unwrap().len() as usize;
        fs::write(table, vec![0; len]).unwrap();
    }
    assert_eq!(open_error(&dir), Some(StatusCode::Corruption));
}

#[test]
fn a_missing_current_file_is_corruption_not_a_new_database() {
    let dir = one_table("no-current");
    fs::remove_file(dir.join("CURRENT")).unwrap();
    assert_eq!(open_error(&dir), Some(StatusCode::Corruption));
}

#[test]
fn what_is_written_after_a_torn_log_survives() {
    let dir = folder("torn-log");
    let mut db = DB::open(&dir, Options::default()).unwrap();
    db.put(b"a", b"1").unwrap();
    db.put(b"b", b"2").unwrap();
    db.close().unwrap();
    let log = files(&dir, "log").pop().unwrap();
    let mut bytes = fs::read(&log).unwrap();
    bytes.truncate(bytes.len() - 3);
    fs::write(&log, bytes).unwrap();

    let mut db = DB::open(&dir, Options::default()).unwrap();
    db.put(b"c", b"3").unwrap();
    db.close().unwrap();
    let mut db = DB::open(&dir, Options::default()).unwrap();
    assert_eq!(db.get(b"a").as_deref(), Some(&b"1"[..]));
    assert_eq!(db.get(b"c").as_deref(), Some(&b"3"[..]));
}

// PATCHED: tests
#[test]
fn a_new_table_reaches_the_disk() {
    let dir = folder("sync");
    let (options, _, synced) = test_disk();
    let mut db = DB::open(&dir, options).unwrap();
    db.put(b"key", b"value").unwrap();
    db.compact_range(b"a", b"z").unwrap();
    let synced = synced.borrow();
    for table in files(&dir, "ldb") {
        assert!(synced.contains(&table), "{table:?} was not synced");
    }
}

#[test]
fn repair_recovers_what_is_still_readable() {
    let dir = one_table("repair");
    let mut db = DB::open(&dir, options()).unwrap();
    db.put(b"newer", b"kept").unwrap();
    db.close().unwrap();
    for table in files(&dir, "ldb") {
        fs::write(table, b"not a table").unwrap();
    }
    DB::repair(&dir, options()).unwrap();
    let mut db = DB::open(&dir, options()).unwrap();
    assert_eq!(db.get(b"newer").as_deref(), Some(&b"kept"[..]));
}
// PATCHED end

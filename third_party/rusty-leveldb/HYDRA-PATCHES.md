# Hydra patches to rusty-leveldb 4.0.2

`crates/hydra-db/tests/leveldb_patches.rs` says what the patches fix and fails
if one is undone. Run it after any change here.

These patches have no test, so change them with care:

- `db_impl.rs`, `compact_range`: each level starts again from the requested
  start key, not from where the level above ended.
- A manifest that cannot be written is replaced on the next edit, and the
  memtable being flushed is kept until then.
- `DB::open` reads every block of every live table before it deletes or
  compacts anything.

Upstream's tests and benchmarks are removed from this copy. Drop the copy, with
its two lines in the root `Cargo.toml`, once a release fixes these.

use super::backup;
use hydra_core::files::{beside, copy_tree, flush, write_atomic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Target<'a> {
    pub prefix: &'a Path,
    pub home: &'a Path,
    pub fresh: Option<&'a Path>,
    pub backups: &'a Path,
}

type Create<'a> = &'a mut dyn FnMut(&Path) -> Result<(), String>;

const ASIDE: &str = ".hydraplus-old";
const TRASH: &str = ".hydraplus-trash";
const PARTIAL: &str = ".hydraplus-partial";
const PREFIX_ENTRIES: [&str; 11] = [
    "drive_c",
    "dosdevices",
    "pfx",
    "pfx.lock",
    "config_info",
    "version",
    "tracked_files",
    "creation_sync_guard",
    ".update-timestamp",
    "gstreamer-1.0",
    "upscaler_files",
];

fn error(context: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{context}: {error}")
}

fn belongs_to_a_prefix(name: &str) -> bool {
    PREFIX_ENTRIES.contains(&name)
        || name.contains(".reg.")
        || [".reg", ".log", ".cache", ".dxvk-cache"]
            .iter()
            .any(|end| name.ends_with(end))
        || ["shadercache", "winetricks", "vkd3d", ".hydra"]
            .iter()
            .any(|start| name.starts_with(start))
}

pub(super) fn in_steam(path: &Path) -> bool {
    let parts: Vec<_> = path.components().map(|part| part.as_os_str()).collect();
    parts
        .windows(2)
        .any(|pair| pair[0] == "steamapps" && pair[1] == "compatdata")
}

pub fn check_removable(prefix: &Path, home: &Path) -> Result<(), String> {
    let shown = prefix.display();
    if !prefix.is_absolute() {
        return Err(format!("{shown} is not a full path"));
    }
    let meta = prefix.symlink_metadata().map_err(error("the prefix"))?;
    if meta.is_symlink() {
        return Err(format!("{shown} is a link, so it is left alone"));
    }
    let real = prefix.canonicalize().map_err(error("the prefix"))?;
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    if home.starts_with(&real) {
        return Err(format!("{shown} holds your home folder"));
    }
    if in_steam(&real) {
        return Err(format!("{shown} belongs to Steam"));
    }
    let root = backup::drive_root(&real).ok_or_else(|| format!("{shown} is not a Wine prefix"))?;
    for folder in [&real, &root] {
        for entry in std::fs::read_dir(folder).map_err(error("the prefix"))? {
            let name = entry.map_err(error("the prefix"))?.file_name();
            let name = name.to_string_lossy();
            if !belongs_to_a_prefix(&name) {
                return Err(format!(
                    "{shown} also holds {name}, which is not part of a Wine prefix"
                ));
            }
        }
    }
    Ok(())
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    pending: BTreeMap<PathBuf, PathBuf>,
}

static STATE: Mutex<()> = Mutex::new(());

fn load(state: &Path) -> Result<State, String> {
    let bytes = match std::fs::read(state) {
        Ok(bytes) => bytes,
        Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {
            return Ok(State::default());
        }
        Err(failed) => return Err(error("wine manager state")(failed)),
    };
    serde_json::from_slice(&bytes).or_else(|damaged| {
        log::error!(target: "wine-manager", "{} is damaged: {damaged}", state.display());
        std::fs::rename(state, beside(state, ".damaged")).map_err(error("wine manager state"))?;
        Ok(State::default())
    })
}

fn update(
    state: &Path,
    change: impl FnOnce(&mut BTreeMap<PathBuf, PathBuf>),
) -> Result<(), String> {
    let _lock = STATE.lock().unwrap_or_else(|error| error.into_inner());
    let mut value = load(state)?;
    change(&mut value.pending);
    let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    write_atomic(state, &bytes).map_err(error("wine manager state"))
}

pub fn pending(state: &Path) -> BTreeMap<PathBuf, PathBuf> {
    waiting(state).unwrap_or_default()
}

fn waiting(state: &Path) -> Result<BTreeMap<PathBuf, PathBuf>, String> {
    let _lock = STATE.lock().unwrap_or_else(|error| error.into_inner());
    load(state).map(|state| state.pending)
}

fn discard(folder: &Path, prefix: &Path) -> std::io::Result<()> {
    let mut number = 0;
    let trash = loop {
        let trash = beside(prefix, &format!("{TRASH}{number}"));
        if trash.symlink_metadata().is_err() || std::fs::remove_dir_all(&trash).is_ok() {
            break trash;
        }
        number += 1;
    };
    std::fs::rename(folder, &trash)?;
    if let Err(error) = std::fs::remove_dir_all(&trash) {
        log::warn!(target: "wine-manager", "{} is left over: {error}", trash.display());
    }
    Ok(())
}

fn back_up(target: &Target) -> Result<PathBuf, String> {
    check_removable(target.prefix, target.home)?;
    backup::backup(target.prefix, target.fresh, target.backups)?
        .ok_or_else(|| "there was nothing to back up".to_string())
}

pub fn recreate(target: &Target, create: Create) -> Result<(), String> {
    let prefix: PathBuf = target.prefix.components().collect();
    let aside = beside(&prefix, ASIDE);
    if aside.symlink_metadata().is_ok() {
        return Err(format!(
            "{} is left from an earlier attempt; move it away first",
            aside.display()
        ));
    }
    let archive = back_up(target)?;
    std::fs::rename(&prefix, &aside).map_err(error("setting the prefix aside"))?;
    if let Err(failed) = create(&prefix).and_then(|()| backup::restore(&archive, &prefix)) {
        let _ = std::fs::remove_dir_all(&prefix);
        std::fs::rename(&aside, &prefix).map_err(|error| {
            format!(
                "{failed}; the old prefix is at {}: {error}",
                aside.display()
            )
        })?;
        return Err(failed);
    }
    if let Err(error) = discard(&aside, &prefix) {
        log::warn!(target: "wine-manager", "{} is left over: {error}", aside.display());
    }
    Ok(())
}

pub fn delete(target: &Target, state: &Path) -> Result<(), String> {
    let archive = back_up(target)?;
    let prefix = target.prefix.to_path_buf();
    update(state, |pending| {
        pending.insert(prefix, archive);
    })?;
    discard(target.prefix, target.prefix).map_err(|failed| {
        let undone = update(state, |pending| {
            pending.remove(target.prefix);
        });
        if let Err(error) = undone {
            log::error!(target: "wine-manager", "{error}");
        }
        error("deleting the prefix")(failed)
    })
}

pub fn move_to(target: &Target, to: &Path) -> Result<(), String> {
    let from = target.prefix;
    if !to.is_absolute() || to.starts_with(from) {
        return Err(format!("{} cannot hold this prefix", to.display()));
    }
    let empty = match std::fs::read_dir(to) {
        Ok(mut entries) => entries.next().is_none(),
        Err(missing) => missing.kind() == std::io::ErrorKind::NotFound,
    };
    if !empty {
        return Err(format!("{} is not an empty folder", to.display()));
    }
    back_up(target)?;
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(error("moving"))?;
    }
    match std::fs::rename(from, to) {
        Err(crossed) if crossed.kind() == std::io::ErrorKind::CrossesDevices => {}
        moved => return moved.map_err(error("moving")),
    }
    carry_over(from, to)
}

fn carry_over(from: &Path, to: &Path) -> Result<(), String> {
    let partial = beside(to, PARTIAL);
    let _ = std::fs::remove_dir_all(&partial);
    let copied = copy_tree(from, &partial)
        .and_then(|()| flush(&partial))
        .and_then(|()| std::fs::rename(&partial, to));
    if let Err(failed) = copied {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(error("moving")(failed));
    }
    if let Err(error) = discard(from, from) {
        log::warn!(target: "wine-manager", "{} is left over: {error}", from.display());
    }
    Ok(())
}

pub fn missing_backup(prefix: &Path, state: &Path) -> Option<PathBuf> {
    pending(state)
        .remove(prefix)
        .filter(|archive| !archive.is_file())
}

pub fn start_fresh(prefix: &Path, state: &Path) -> Result<(), String> {
    update(state, |pending| {
        pending.remove(prefix);
    })
}

pub fn restore_pending(prefix: &Path, state: &Path, create: Create) -> Result<bool, String> {
    let Some(archive) = waiting(state)?.remove(prefix) else {
        return Ok(false);
    };
    if !archive.is_file() {
        return Err(format!("{} is missing", archive.display()));
    }
    if backup::drive_root(prefix).is_none() {
        create(prefix)?;
    }
    backup::restore(&archive, prefix)?;
    start_fresh(prefix, state)?;
    Ok(true)
}

pub fn forget(prefix: &Path, backups: &Path, state: &Path) -> Result<(), String> {
    if waiting(state)?.contains_key(prefix) {
        start_fresh(prefix, state)?;
    }
    for backup in backup::list(backups) {
        std::fs::remove_file(backup.path).map_err(error("deleting the backup"))?;
    }
    let _ = std::fs::remove_dir(backups);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    const USER: &str = "drive_c/users/steamuser";

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "hydra-wine-prefix-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, relative: &str, text: &str) {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn read(&self, relative: &str) -> String {
            std::fs::read_to_string(self.0.join(relative)).unwrap_or_default()
        }

        fn prefix(&self) -> PathBuf {
            self.write(&format!("prefix/{USER}/save"), "level 7");
            self.write("prefix/drive_c/windows/installed.dll", "extra");
            self.write("prefix/user.reg", "WINE REGISTRY Version 2\n");
            self.write("prefix/system.reg", "WINE REGISTRY Version 2\n");
            self.0.join("prefix")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fresh_prefix(prefix: &Path) -> Result<(), String> {
        std::fs::create_dir_all(prefix.join(USER)).map_err(|e| e.to_string())?;
        std::fs::write(prefix.join("new-marker.reg"), "").map_err(|e| e.to_string())
    }

    macro_rules! target {
        ($scratch:ident, $prefix:ident) => {
            Target {
                prefix: &$prefix,
                home: &$scratch.0.join("home"),
                fresh: None,
                backups: &$scratch.0.join("backups"),
            }
        };
    }

    #[test]
    fn only_a_folder_that_is_just_a_prefix_may_be_removed() {
        let scratch = Scratch::new();
        let home = scratch.0.join("home");
        let prefix = scratch.prefix();
        assert_eq!(check_removable(&prefix, &home), Ok(()));
        assert!(check_removable(Path::new("/"), &home).is_err());
        assert!(check_removable(Path::new("relative"), &home).is_err());
        assert!(check_removable(&scratch.0, &home).is_err());

        scratch.write("home/drive_c/x", "");
        assert!(check_removable(&home, &home).is_err());
        assert!(check_removable(&prefix, &prefix.join("home")).is_err());

        std::os::unix::fs::symlink(&prefix, scratch.0.join("link")).unwrap();
        assert!(check_removable(&scratch.0.join("link"), &home).is_err());

        scratch.write("lib/steamapps/compatdata/10/pfx/drive_c/x", "");
        let steam = scratch.0.join("lib/steamapps/compatdata/10");
        assert!(check_removable(&steam, &home).is_err());

        scratch.write("prefix/Game.exe", "");
        let refused = check_removable(&prefix, &home).unwrap_err();
        assert!(refused.contains("Game.exe"), "{refused}");
    }

    #[test]
    fn recreate_keeps_saves_and_drops_the_rest() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        recreate(&target!(scratch, prefix), &mut fresh_prefix).unwrap();
        assert_eq!(scratch.read(&format!("prefix/{USER}/save")), "level 7");
        assert!(prefix.join("new-marker.reg").exists());
        assert!(!prefix.join("drive_c/windows/installed.dll").exists());
        assert_eq!(backup::list(&scratch.0.join("backups")).len(), 1);
        assert!(!scratch.0.join("prefix.hydraplus-old").exists());
    }

    #[test]
    fn a_recreate_that_fails_puts_the_old_prefix_back() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let mut broken = |prefix: &Path| {
            std::fs::create_dir_all(prefix.join("drive_c")).unwrap();
            Err("no network".to_string())
        };
        assert!(
            recreate(&target!(scratch, prefix), &mut broken)
                .unwrap_err()
                .contains("no network")
        );
        assert_eq!(
            scratch.read("prefix/drive_c/windows/installed.dll"),
            "extra"
        );
        assert!(!scratch.0.join("prefix.hydraplus-old").exists());
    }

    #[test]
    fn nothing_changes_when_the_backup_fails() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        std::fs::write(scratch.0.join("backups"), "not a folder").unwrap();
        let state = scratch.0.join("state.json");
        let target = target!(scratch, prefix);
        assert!(recreate(&target, &mut fresh_prefix).is_err());
        assert!(delete(&target, &state).is_err());
        assert!(move_to(&target, &scratch.0.join("moved")).is_err());
        assert_eq!(
            scratch.read("prefix/drive_c/windows/installed.dll"),
            "extra"
        );
        assert!(pending(&state).is_empty());
    }

    #[test]
    fn a_deleted_prefix_is_restored_when_it_is_next_created() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        delete(&target!(scratch, prefix), &state).unwrap();
        assert!(!prefix.exists());
        assert_eq!(pending(&state).len(), 1);
        assert_eq!(
            restore_pending(&prefix, &state, &mut fresh_prefix),
            Ok(true)
        );
        assert_eq!(scratch.read(&format!("prefix/{USER}/save")), "level 7");
        assert!(pending(&state).is_empty());
        assert_eq!(
            restore_pending(&prefix, &state, &mut fresh_prefix),
            Ok(false)
        );
    }

    #[test]
    fn a_failed_restore_is_tried_again_next_time() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        delete(&target!(scratch, prefix), &state).unwrap();
        let mut broken = |_: &Path| Err("offline".to_string());
        assert!(restore_pending(&prefix, &state, &mut broken).is_err());
        assert_eq!(pending(&state).len(), 1);
    }

    #[test]
    fn deleting_the_backup_forgets_the_pending_restore() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        let backups = scratch.0.join("backups");
        delete(&target!(scratch, prefix), &state).unwrap();
        forget(&prefix, &backups, &state).unwrap();
        assert!(pending(&state).is_empty());
        assert!(backup::list(&backups).is_empty());
    }

    #[test]
    fn a_move_renames_and_never_lands_on_other_files() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let target = target!(scratch, prefix);
        scratch.write("taken/file", "");
        assert!(move_to(&target, &scratch.0.join("taken")).is_err());
        assert!(move_to(&target, &prefix.join("inside")).is_err());
        let to = scratch.0.join("elsewhere/prefix");
        move_to(&target, &to).unwrap();
        assert!(!prefix.exists());
        assert_eq!(
            scratch.read(&format!("elsewhere/prefix/{USER}/save")),
            "level 7"
        );
    }

    fn lock_down(prefix: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let locked = prefix.join("drive_c/windows");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        locked
    }

    fn unlock_all(root: &Path) {
        use std::os::unix::fs::PermissionsExt;
        for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                let _ =
                    std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(0o700));
                unlock_all(&entry.path());
            }
        }
    }

    #[test]
    fn a_recreate_succeeds_when_only_the_cleanup_fails() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        lock_down(&prefix);
        let first = recreate(&target!(scratch, prefix), &mut fresh_prefix);
        let second = recreate(&target!(scratch, prefix), &mut fresh_prefix);
        unlock_all(&scratch.0);
        assert_eq!((first, second), (Ok(()), Ok(())));
        assert_eq!(scratch.read(&format!("prefix/{USER}/save")), "level 7");
    }

    #[test]
    fn a_move_to_another_drive_succeeds_when_only_the_cleanup_fails() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        lock_down(&prefix);
        let moved = carry_over(&prefix, &scratch.0.join("moved"));
        unlock_all(&scratch.0);
        assert_eq!(moved, Ok(()));
        assert!(!prefix.exists());
        assert_eq!(scratch.read(&format!("moved/{USER}/save")), "level 7");
    }

    #[test]
    fn a_delete_never_leaves_half_a_prefix() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        lock_down(&prefix);
        let deleted = delete(&target!(scratch, prefix), &state);
        unlock_all(&scratch.0);
        assert_eq!(deleted, Ok(()));
        assert!(!prefix.exists());
        assert_eq!(pending(&state).len(), 1);
    }

    #[test]
    fn a_delete_that_cannot_start_leaves_nothing_to_restore() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new();
        let made = scratch.prefix();
        let parent = scratch.0.join("parent");
        std::fs::create_dir(&parent).unwrap();
        let prefix = parent.join("prefix");
        std::fs::rename(&made, &prefix).unwrap();
        let state = scratch.0.join("state.json");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o500)).unwrap();
        let deleted = delete(&target!(scratch, prefix), &state);
        unlock_all(&scratch.0);
        assert!(deleted.is_err());
        assert!(prefix.join("drive_c/windows/installed.dll").exists());
        assert!(pending(&state).is_empty());
    }

    #[test]
    fn a_restore_during_a_delete_stays_restored() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        delete(&target!(scratch, prefix), &state).unwrap();
        let other = scratch.0.join("other");
        let mut create = |prefix: &Path| {
            update(&state, |pending| {
                pending.insert(other.clone(), "other.tar.zst".into());
            })?;
            fresh_prefix(prefix)
        };
        assert_eq!(restore_pending(&prefix, &state, &mut create), Ok(true));
        assert_eq!(pending(&state).into_keys().collect::<Vec<_>>(), [other]);
    }

    proptest::proptest! {
        #[test]
        fn a_damaged_state_never_stops_a_launch(bytes in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..64)) {
            let scratch = Scratch::new();
            let state = scratch.0.join("state.json");
            std::fs::write(&state, &bytes).unwrap();
            let found = restore_pending(&scratch.0.join("prefix"), &state, &mut fresh_prefix);
            proptest::prop_assert_eq!(found, Ok(false));
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]
        #[test]
        fn files_that_cannot_be_removed_never_stop_an_action(
            folders in proptest::collection::btree_map("[a-z]{1,4}(/[a-z]{1,4}){0,2}", proptest::bool::ANY, 1..6),
            action in 0usize..3,
            times in 1usize..4,
        ) {
            use std::os::unix::fs::PermissionsExt;
            let scratch = Scratch::new();
            let state = scratch.0.join("state.json");
            let moved = scratch.0.join("moved");
            let mut outcomes = Vec::new();
            for _ in 0..times {
                let prefix = scratch.prefix();
                for folder in folders.keys() {
                    scratch.write(&format!("prefix/drive_c/windows/{folder}/file.dll"), "x");
                }
                for (folder, locked) in &folders {
                    let mode = if *locked { 0o500 } else { 0o700 };
                    let path = prefix.join("drive_c/windows").join(folder);
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
                }
                let target = target!(scratch, prefix);
                outcomes.push(match action {
                    0 => recreate(&target, &mut fresh_prefix),
                    1 => carry_over(&prefix, &moved),
                    _ => delete(&target, &state),
                });
                outcomes.push(match action {
                    0 if prefix.join("new-marker.reg").exists() => Ok(()),
                    1 | 2 if !prefix.exists() => Ok(()),
                    _ => Err("the old prefix is still there".into()),
                });
                if action == 2 {
                    outcomes.push(restore_pending(&prefix, &state, &mut fresh_prefix).map(|_| ()));
                }
                let kept = if action == 1 { "moved" } else { "prefix" };
                if scratch.read(&format!("{kept}/{USER}/save")) != "level 7" {
                    outcomes.push(Err("the save is lost".into()));
                }
                for used in [&prefix, &moved] {
                    unlock_all(used);
                    let _ = std::fs::remove_dir_all(used);
                }
            }
            unlock_all(&scratch.0);
            proptest::prop_assert_eq!(outcomes.into_iter().collect::<Result<Vec<_>, _>>().err(), None);
        }
    }

    #[test]
    fn a_missing_backup_is_reported_and_restored_once_it_is_back() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        delete(&target!(scratch, prefix), &state).unwrap();
        assert_eq!(missing_backup(&prefix, &state), None);
        let (backups, away) = (scratch.0.join("backups"), scratch.0.join("unplugged"));
        std::fs::rename(&backups, &away).unwrap();
        let archive = missing_backup(&prefix, &state).unwrap();
        assert!(restore_pending(&prefix, &state, &mut fresh_prefix).is_err());
        assert!(!prefix.exists());
        assert_eq!(missing_backup(&prefix, &state), Some(archive));
        std::fs::rename(&away, &backups).unwrap();
        assert_eq!(missing_backup(&prefix, &state), None);
        assert_eq!(
            restore_pending(&prefix, &state, &mut fresh_prefix),
            Ok(true)
        );
        assert_eq!(scratch.read(&format!("prefix/{USER}/save")), "level 7");
    }

    #[test]
    fn starting_fresh_forgets_the_restore_and_keeps_the_backup() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        let state = scratch.0.join("state.json");
        delete(&target!(scratch, prefix), &state).unwrap();
        start_fresh(&prefix, &state).unwrap();
        assert_eq!(
            restore_pending(&prefix, &state, &mut fresh_prefix),
            Ok(false)
        );
        assert_eq!(backup::list(&scratch.0.join("backups")).len(), 1);
    }

    proptest::proptest! {
        #[test]
        fn a_missing_backup_is_never_forgotten(launches in 1usize..5, other in "[a-z]{1,8}") {
            let scratch = Scratch::new();
            let state = scratch.0.join("state.json");
            let prefix = scratch.0.join("prefix");
            let archive = scratch.0.join(format!("{other}/1.tar.zst"));
            update(&state, |pending| {
                pending.insert(prefix.clone(), archive.clone());
            })
            .unwrap();
            for _ in 0..launches {
                let _ = restore_pending(&prefix, &state, &mut fresh_prefix);
            }
            proptest::prop_assert_eq!(missing_backup(&prefix, &state), Some(archive));
        }
    }
}

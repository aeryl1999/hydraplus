use super::backup;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Target<'a> {
    pub prefix: &'a Path,
    pub home: &'a Path,
    pub fresh: Option<&'a Path>,
    pub backups: &'a Path,
}

type Create<'a> = &'a mut dyn FnMut(&Path) -> Result<(), String>;

const ASIDE: &str = ".hydraplus-old";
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

fn load(state: &Path) -> Result<State, String> {
    match std::fs::read(state) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| error.to_string()),
        Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
        Err(failed) => Err(error("wine manager state")(failed)),
    }
}

fn save(state: &Path, value: &State) -> Result<(), String> {
    let context = error("wine manager state");
    if let Some(parent) = state.parent() {
        std::fs::create_dir_all(parent).map_err(&context)?;
    }
    let bytes = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    let partial = state.with_extension("json.partial");
    std::fs::write(&partial, bytes).map_err(&context)?;
    std::fs::rename(&partial, state).map_err(&context)
}

pub fn pending(state: &Path) -> BTreeMap<PathBuf, PathBuf> {
    load(state).map(|state| state.pending).unwrap_or_default()
}

fn back_up(target: &Target) -> Result<PathBuf, String> {
    check_removable(target.prefix, target.home)?;
    backup::backup(target.prefix, target.fresh, target.backups)?
        .ok_or_else(|| "there was nothing to back up".to_string())
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

pub fn recreate(target: &Target, create: Create) -> Result<(), String> {
    let prefix: PathBuf = target.prefix.components().collect();
    let aside = sibling(&prefix, ASIDE);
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
    std::fs::remove_dir_all(&aside).map_err(error("removing the old prefix"))
}

pub fn delete(target: &Target, state: &Path) -> Result<(), String> {
    let mut value = load(state)?;
    let archive = back_up(target)?;
    value.pending.insert(target.prefix.to_path_buf(), archive);
    save(state, &value)?;
    std::fs::remove_dir_all(target.prefix).map_err(error("deleting the prefix"))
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
    let partial = sibling(to, PARTIAL);
    let _ = std::fs::remove_dir_all(&partial);
    let copied = copy_tree(from, &partial)
        .and_then(|()| flush(&partial))
        .and_then(|()| std::fs::rename(&partial, to).map_err(error("moving")));
    if let Err(failed) = copied {
        let _ = std::fs::remove_dir_all(&partial);
        return Err(failed);
    }
    std::fs::remove_dir_all(from).map_err(error("removing the old prefix"))
}

fn flush(path: &Path) -> Result<(), String> {
    use std::os::fd::AsRawFd;
    let folder = std::fs::File::open(path).map_err(error("moving"))?;
    if unsafe { libc::syncfs(folder.as_raw_fd()) } != 0 {
        return Err(error("moving")(std::io::Error::last_os_error()));
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let context = error("copying the prefix");
    std::fs::create_dir(to).map_err(&context)?;
    for entry in std::fs::read_dir(from).map_err(&context)? {
        let entry = entry.map_err(&context)?;
        let kind = entry.file_type().map_err(&context)?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_symlink() {
            let link = std::fs::read_link(entry.path()).map_err(&context)?;
            std::os::unix::fs::symlink(link, target).map_err(&context)?;
        } else if kind.is_file() {
            let copied = std::fs::copy(entry.path(), target).map_err(&context)?;
            if copied != entry.metadata().map_err(&context)?.len() {
                return Err(format!(
                    "{} changed while it was copied",
                    entry.path().display()
                ));
            }
        }
    }
    let mode = std::fs::metadata(from).map_err(&context)?.permissions();
    std::fs::set_permissions(to, mode).map_err(&context)
}

pub fn restore_pending(prefix: &Path, state: &Path, create: Create) -> Result<bool, String> {
    let mut value = load(state)?;
    let Some(archive) = value.pending.get(prefix).cloned() else {
        return Ok(false);
    };
    let found = archive.is_file();
    if found {
        if backup::drive_root(prefix).is_none() {
            create(prefix)?;
        }
        backup::restore(&archive, prefix)?;
    }
    value.pending.remove(prefix);
    save(state, &value)?;
    Ok(found)
}

pub fn forget(prefix: &Path, backups: &Path, state: &Path) -> Result<(), String> {
    let mut value = load(state)?;
    if value.pending.remove(prefix).is_some() {
        save(state, &value)?;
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

    #[test]
    fn a_copy_to_another_drive_keeps_links_and_contents() {
        let scratch = Scratch::new();
        let prefix = scratch.prefix();
        std::os::unix::fs::symlink(".", prefix.join("pfx")).unwrap();
        let to = scratch.0.join("copy");
        copy_tree(&prefix, &to).unwrap();
        assert_eq!(scratch.read(&format!("copy/{USER}/save")), "level 7");
        assert_eq!(std::fs::read_link(to.join("pfx")).unwrap(), Path::new("."));
    }
}

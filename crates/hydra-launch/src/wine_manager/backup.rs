use super::registry::Registry;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const KEPT: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    pub taken_ms: u64,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub files: usize,
    pub bytes: u64,
    pub registry_values: usize,
}

const SUFFIX: &str = ".tar.zst";
const PARTIAL: &str = ".partial";
const REGISTRY: &str = "registry.reg";
const TOP: &str = "prefix";
const KEPT_AT_TOP: &str = ".hydra";
const CACHES: [&str; 5] = ["d3dscache", "dxcache", "glcache", "shadercache", "gpucache"];

fn error(context: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{context}: {error}")
}

pub fn drive_root(prefix: &Path) -> Option<PathBuf> {
    [prefix.to_path_buf(), prefix.join("pfx")]
        .into_iter()
        .find(|root| root.join("drive_c").is_dir())
}

struct Item {
    path: PathBuf,
    name: PathBuf,
    size: Option<u64>,
}

fn skipped(parts: &[String], folder: bool) -> bool {
    let Some(last) = parts.last() else {
        return false;
    };
    if !folder {
        return last.ends_with(".dxvk-cache");
    }
    let temp = last == "temp"
        && (parts.len() == 2 || (parts.len() == 4 && parts[1] == "appdata" && parts[2] == "local"));
    temp || CACHES.contains(&last.as_str())
}

fn walk(
    path: &Path,
    name: &Path,
    parts: &mut Vec<String>,
    found: &mut Vec<Item>,
) -> Result<(), String> {
    for entry in std::fs::read_dir(path).map_err(error("reading the prefix"))? {
        let entry = entry.map_err(error("reading the prefix"))?;
        let kind = entry.file_type().map_err(error("reading the prefix"))?;
        if !(kind.is_dir() || kind.is_file() || kind.is_symlink()) {
            continue;
        }
        parts.push(entry.file_name().to_string_lossy().to_lowercase());
        if !skipped(parts, kind.is_dir()) {
            let size = if kind.is_file() {
                Some(entry.metadata().map_err(error("reading the prefix"))?.len())
            } else {
                None
            };
            let name = name.join(entry.file_name());
            found.push(Item {
                path: entry.path(),
                name: name.clone(),
                size,
            });
            if kind.is_dir() {
                walk(&entry.path(), &name, parts, found)?;
            }
        }
        parts.pop();
    }
    Ok(())
}

fn user_files(root: &Path) -> Result<Vec<Item>, String> {
    let users = root.join("drive_c").join("users");
    let mut found = Vec::new();
    if users.is_dir() {
        walk(&users, Path::new("users"), &mut Vec::new(), &mut found)?;
    }
    Ok(found)
}

fn top_files(root: &Path) -> Result<Vec<Item>, String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(root).map_err(error("reading the prefix"))? {
        let entry = entry.map_err(error("reading the prefix"))?;
        let name = entry.file_name();
        let kept = name.to_string_lossy().starts_with(KEPT_AT_TOP);
        if kept
            && entry
                .file_type()
                .map_err(error("reading the prefix"))?
                .is_file()
        {
            found.push(Item {
                path: entry.path(),
                name: Path::new(TOP).join(name),
                size: None,
            });
        }
    }
    Ok(found)
}

fn read_registry(path: &Path) -> Result<Registry, String> {
    std::fs::read_to_string(path)
        .map(|text| Registry::parse(&text))
        .map_err(error("registry"))
}

fn changed_values(root: &Path, fresh: Option<&Path>) -> Result<Registry, String> {
    let fresh = fresh.map(read_registry).transpose()?.unwrap_or_default();
    let user = root.join("user.reg");
    if !user.exists() {
        return Ok(Registry::default());
    }
    Ok(read_registry(&user)?.diff(&fresh))
}

pub fn summary(prefix: &Path, fresh: Option<&Path>) -> Result<Summary, String> {
    let Some(root) = drive_root(prefix) else {
        return Ok(Summary::default());
    };
    let mut summary = Summary {
        registry_values: changed_values(&root, fresh)?.values(),
        ..Summary::default()
    };
    for size in user_files(&root)?.iter().filter_map(|item| item.size) {
        summary.files += 1;
        summary.bytes += size;
    }
    Ok(summary)
}

fn write_archive(target: &Path, items: &[Item], registry: &Registry) -> Result<(), String> {
    let context = error("backup");
    let file = std::fs::File::create(target).map_err(&context)?;
    let mut encoder = zstd::Encoder::new(file, 3).map_err(&context)?;
    encoder.include_checksum(true).map_err(&context)?;
    let mut builder = tar::Builder::new(encoder);
    builder.follow_symlinks(false);
    let text = registry.to_text();
    let mut header = tar::Header::new_gnu();
    header.set_size(text.len() as u64);
    header.set_mode(0o600);
    builder
        .append_data(&mut header, REGISTRY, text.as_bytes())
        .map_err(&context)?;
    for item in items {
        builder
            .append_path_with_name(&item.path, &item.name)
            .map_err(&context)?;
    }
    let file = builder
        .into_inner()
        .and_then(|encoder| encoder.finish())
        .map_err(&context)?;
    file.sync_all().map_err(&context)
}

pub fn backup(prefix: &Path, fresh: Option<&Path>, dir: &Path) -> Result<Option<PathBuf>, String> {
    let Some(root) = drive_root(prefix) else {
        return Ok(None);
    };
    let registry = changed_values(&root, fresh)?;
    let mut items = user_files(&root)?;
    items.extend(top_files(&root)?);
    std::fs::create_dir_all(dir).map_err(error("backup folder"))?;
    let mut taken = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or_default();
    if let Some(newest) = list(dir).first() {
        taken = taken.max(newest.taken_ms + 1);
    }
    let target = dir.join(format!("{taken}{SUFFIX}"));
    let partial = dir.join(format!("{taken}{SUFFIX}{PARTIAL}"));
    let written = write_archive(&partial, &items, &registry)
        .and_then(|()| std::fs::rename(&partial, &target).map_err(error("backup")));
    if let Err(failed) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(failed);
    }
    for old in list(dir).into_iter().skip(KEPT) {
        let _ = std::fs::remove_file(old.path);
    }
    Ok(Some(target))
}

fn restore_registry(user: &Path, patch: &str) -> Result<(), String> {
    let patch = Registry::parse(patch);
    if patch.is_empty() {
        return Ok(());
    }
    let mut registry = if user.exists() {
        read_registry(user)?
    } else {
        Registry::default()
    };
    registry.merge(&patch);
    let partial = user.with_extension("reg.partial");
    std::fs::write(&partial, registry.to_text()).map_err(error("registry"))?;
    std::fs::rename(&partial, user).map_err(error("registry"))
}

pub fn restore(archive: &Path, prefix: &Path) -> Result<(), String> {
    let context = error("restore");
    let root = drive_root(prefix).ok_or("the prefix has not been created")?;
    let drive = root.join("drive_c");
    let file = std::fs::File::open(archive).map_err(&context)?;
    let mut tar = tar::Archive::new(zstd::Decoder::new(file).map_err(&context)?);
    for entry in tar.entries().map_err(&context)? {
        let mut entry = entry.map_err(&context)?;
        let name = entry.path().map_err(&context)?.into_owned();
        if name == Path::new(REGISTRY) {
            let mut patch = String::new();
            entry.read_to_string(&mut patch).map_err(&context)?;
            restore_registry(&root.join("user.reg"), &patch)?;
            continue;
        }
        if let Ok(top) = name.strip_prefix(TOP) {
            let mut parts = top.components();
            if let (Some(std::path::Component::Normal(file)), None) = (parts.next(), parts.next()) {
                entry.unpack(root.join(file)).map_err(&context)?;
            }
            continue;
        }
        if !name.starts_with("users") {
            continue;
        }
        let link = entry.header().entry_type().is_symlink();
        if link && drive.join(&name).symlink_metadata().is_ok() {
            continue;
        }
        entry.unpack_in(&drive).map_err(&context)?;
    }
    Ok(())
}

pub fn list(dir: &Path) -> Vec<Backup> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<Backup> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let taken_ms = name.to_str()?.strip_suffix(SUFFIX)?.parse().ok()?;
            Some(Backup {
                path: entry.path(),
                taken_ms,
                size: entry.metadata().ok()?.len(),
            })
        })
        .collect();
    found.sort_by_key(|backup| std::cmp::Reverse(backup.taken_ms));
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "hydra-wine-backup-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, relative: &str, text: &str) -> PathBuf {
            let path = self.0.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const FRESH: &str = "WINE REGISTRY Version 2\n\n[Software\\\\Wine] 1\n\"Version\"=\"win10\"\n";
    const USED: &str = "WINE REGISTRY Version 2\n\n[Software\\\\Wine] 2\n\"Version\"=\"win10\"\n\n[Software\\\\Game] 2\n\"Level\"=dword:00000007\n";
    const USER: &str = "drive_c/users/steamuser";

    fn used_prefix(scratch: &Scratch) -> PathBuf {
        scratch.write(&format!("used/{USER}/Documents/save.dat"), "level 7");
        scratch.write(
            &format!("used/{USER}/AppData/Roaming/Game/options.ini"),
            "hd",
        );
        scratch.write(&format!("used/{USER}/Documents/Temp/kept.dat"), "kept");
        scratch.write(&format!("used/{USER}/AppData/Local/Temp/junk"), "x");
        scratch.write(&format!("used/{USER}/AppData/Local/D3DSCache/junk"), "x");
        scratch.write(
            &format!("used/{USER}/AppData/Local/NVIDIA/DXCache/junk"),
            "x",
        );
        scratch.write(&format!("used/{USER}/AppData/Local/Game/a.dxvk-cache"), "x");
        scratch.write("used/drive_c/windows/system.dll", "big");
        scratch.write("used/user.reg", USED);
        scratch.write("used/.hydra-cloud-save-environment-id", "env-1");
        std::os::unix::fs::symlink(
            "Documents",
            scratch.0.join("used").join(USER).join("My Documents"),
        )
        .unwrap();
        scratch.0.join("used")
    }

    #[test]
    fn user_files_and_changed_registry_values_come_back_in_a_new_prefix() {
        let scratch = Scratch::new();
        let used = used_prefix(&scratch);
        let fresh = scratch.write("default.reg", FRESH);
        assert_eq!(
            summary(&used, Some(&fresh)).unwrap(),
            Summary {
                files: 3,
                bytes: 13,
                registry_values: 1
            }
        );
        let archive = backup(&used, Some(&fresh), &scratch.0.join("backups"))
            .unwrap()
            .unwrap();
        scratch.write("new/user.reg", FRESH);
        std::fs::create_dir_all(scratch.0.join("new").join(USER)).unwrap();
        let new = scratch.0.join("new");
        restore(&archive, &new).unwrap();
        let user = new.join(USER);
        let read = |path: &str| std::fs::read_to_string(user.join(path)).unwrap();
        assert_eq!(read("Documents/save.dat"), "level 7");
        assert_eq!(read("AppData/Roaming/Game/options.ini"), "hd");
        assert_eq!(read("Documents/Temp/kept.dat"), "kept");
        assert!(user.join("My Documents").is_symlink());
        for gone in [
            "AppData/Local/Temp",
            "AppData/Local/D3DSCache",
            "AppData/Local/NVIDIA/DXCache",
            "AppData/Local/Game/a.dxvk-cache",
        ] {
            assert!(!user.join(gone).exists(), "{gone}");
        }
        assert!(!new.join("drive_c/windows").exists());
        assert_eq!(
            std::fs::read_to_string(new.join(".hydra-cloud-save-environment-id")).unwrap(),
            "env-1"
        );
        let registry = std::fs::read_to_string(new.join("user.reg")).unwrap();
        assert!(registry.contains("\"Level\"=dword:00000007"), "{registry}");
        restore(&archive, &new).unwrap();
    }

    #[test]
    fn a_compatdata_folder_is_read_through_its_pfx() {
        let scratch = Scratch::new();
        scratch.write(&format!("data/pfx/{USER}/save"), "s");
        let data = scratch.0.join("data");
        assert_eq!(drive_root(&data), Some(data.join("pfx")));
        assert_eq!(summary(&data, None).unwrap().files, 1);
    }

    #[test]
    fn a_missing_prefix_needs_no_backup_and_a_failed_one_leaves_no_file() {
        let scratch = Scratch::new();
        let backups = scratch.0.join("backups");
        assert_eq!(backup(&scratch.0.join("never"), None, &backups), Ok(None));
        let used = used_prefix(&scratch);
        assert!(backup(&used, Some(&scratch.0.join("no.reg")), &backups).is_err());
        let locked = used.join(USER).join("Documents/save.dat");
        std::fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o000))
            .unwrap();
        assert!(backup(&used, None, &backups).is_err());
        assert!(list(&backups).is_empty());
        assert_eq!(
            std::fs::read_dir(&backups)
                .map(|found| found.count())
                .unwrap_or(0),
            0
        );
    }

    #[test]
    fn only_the_three_newest_backups_are_kept() {
        let scratch = Scratch::new();
        let used = used_prefix(&scratch);
        let backups = scratch.0.join("backups");
        let taken: Vec<PathBuf> = (0..5)
            .map(|_| backup(&used, None, &backups).unwrap().unwrap())
            .collect();
        let kept: Vec<PathBuf> = list(&backups).into_iter().map(|b| b.path).collect();
        assert_eq!(kept, [&taken[4], &taken[3], &taken[2]].map(Clone::clone));
        assert!(list(&backups)[0].size > 0);
    }
}

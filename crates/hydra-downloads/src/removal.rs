//! Removing a download's files (not an Epic install), optionally with the
//! archive it was extracted from.

use std::path::{Component, Path, PathBuf};

use hydra_db::{Db, keys};
use serde_json::{Map, Value};

use crate::layout;

fn text(download: &Map<String, Value>, key: &str) -> Option<String> {
    download
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `name` in the `base` folder; `None` unless that is strictly inside it.
/// Names come from download sources and servers, and what they name gets
/// written to and deleted.
pub(crate) fn inside(base: &Path, name: &Path) -> Option<PathBuf> {
    let path = base.join(name);
    let safe = !base.as_os_str().is_empty()
        && !name.components().any(|c| matches!(c, Component::ParentDir))
        && path.starts_with(base)
        // by components: "." is the folder itself
        && path.components().ne(base.components());
    safe.then_some(path)
}

/// `<downloadPath>/<folderName>`; `None` when that isn't inside the
/// download path.
pub fn folder_path(download: &Map<String, Value>) -> Option<PathBuf> {
    let base = text(download, "downloadPath")?;
    inside(Path::new(&base), Path::new(&text(download, "folderName")?))
}

/// `sourceArchiveName` inside the download path, never the folder itself or
/// anything outside it.
fn source_archive_path(download: &Map<String, Value>) -> Option<PathBuf> {
    let name = text(download, "sourceArchiveName")?;
    let base = PathBuf::from(text(download, "downloadPath").unwrap_or_default());
    let archive = base.join(&name);
    if Some(&archive) == folder_path(download).as_ref() {
        return None;
    }
    let relative = Path::new(&name);
    if relative.is_absolute()
        || relative
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return None;
    }
    Some(archive)
}

pub fn source_archive(download: &Map<String, Value>) -> Option<PathBuf> {
    source_archive_path(download).filter(|p| p.is_file())
}

pub fn has_source_archive(db: &Db, id: &str) -> bool {
    db.get_in::<Map<String, Value>>(keys::DOWNLOADS, id)
        .as_ref()
        .and_then(source_archive)
        .is_some()
}

/// (pattern index, base name) for multi-volume names.
fn archive_volume(name: &str) -> Option<(usize, String)> {
    let lower = name.to_lowercase();
    let key = |base: &str| {
        if cfg!(windows) {
            base.to_lowercase()
        } else {
            base.to_string()
        }
    };
    // /^(.*)\.part\d+\.rar$/i
    if let Some(stem) = lower.strip_suffix(".rar")
        && let Some(index) = stem.rfind(".part")
        && stem.len() > index + 5
        && stem[index + 5..].chars().all(|c| c.is_ascii_digit())
    {
        return Some((0, key(&name[..index])));
    }
    // /^(.*\.(?:7z|zip|rar))\.\d{3}$/i
    if lower.len() > 4 {
        let (head, tail) = lower.split_at(lower.len() - 4);
        if tail.starts_with('.')
            && tail[1..].chars().all(|c| c.is_ascii_digit())
            && (head.ends_with(".7z") || head.ends_with(".zip") || head.ends_with(".rar"))
        {
            return Some((1, key(&name[..name.len() - 4])));
        }
    }
    // /^(.*)\.(?:rar|r\d{2})$/i
    if let Some(stem) = lower.strip_suffix(".rar") {
        return Some((2, key(&name[..stem.len()])));
    }
    if lower.len() > 4 {
        let (head, tail) = lower.split_at(lower.len() - 4);
        if tail.starts_with(".r") && tail[2..].chars().all(|c| c.is_ascii_digit()) {
            return Some((2, key(&name[..head.len()])));
        }
    }
    None
}

/// Every volume of the same multi-part set.
pub fn archive_volumes(archive: &Path) -> Vec<PathBuf> {
    let Some(name) = archive
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
    else {
        return vec![archive.to_path_buf()];
    };
    let Some(volume) = archive_volume(&name) else {
        return vec![archive.to_path_buf()];
    };
    let directory = archive.parent().unwrap_or(Path::new("."));
    let volumes: Vec<PathBuf> = std::fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter(|e| archive_volume(&e.file_name().to_string_lossy()).as_ref() == Some(&volume))
        .map(|e| e.path())
        .collect();
    if volumes.is_empty() {
        vec![archive.to_path_buf()]
    } else {
        volumes
    }
}

fn is_within(path: &str, folder: &Path) -> bool {
    let (path, folder) = (Path::new(path), folder);
    if cfg!(windows) {
        let p = path.to_string_lossy().to_lowercase().replace('/', "\\");
        let f = folder.to_string_lossy().to_lowercase().replace('/', "\\");
        p == f || p.starts_with(&format!("{}\\", f.trim_end_matches('\\')))
    } else {
        path.starts_with(folder)
    }
}

/// A recursive remove for a folder, which also removes a download that is a
/// single file (an archive never extracted, a ROM) or a link.
fn remove(path: &Path, directory: bool) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    // up to 5 retries, 200 ms apart
    let mut last = None;
    for _ in 0..6 {
        let is_folder = std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir());
        let result = if directory && is_folder {
            std::fs::remove_dir_all(path)
        } else {
            // a Windows folder link or junction goes with remove_dir
            std::fs::remove_file(path).or_else(|error| {
                if directory && path.is_dir() {
                    std::fs::remove_dir(path).map_err(|_| error)
                } else {
                    Err(error)
                }
            })
        };
        match result {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => last = Some(error),
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Err(format!(
        "{}: {}",
        path.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// Removes a Hydra download's files (Epic installs are a TODO).
pub fn delete_game_folder(db: &Db, id: &str, delete_source_archive: bool) -> Result<(), String> {
    // a PS4 PKG extraction of these files stops first
    crate::ps4_pkg::cancel(id);
    let Some(download) = db.get_in::<Map<String, Value>>(keys::DOWNLOADS, id) else {
        return Ok(());
    };
    if download.get("downloader").and_then(Value::as_i64)
        == Some(hydra_core::repacks::Downloader::Epic as i64)
    {
        return Err("TODO(downloads): removing Epic installations".into());
    }
    let folder = folder_path(&download);
    // the record still goes, or the entry could never be removed
    let refused = folder.is_none() && text(&download, "folderName").is_some();
    if refused {
        log::error!("[deleteGameFolder] {id}: not inside its downloads folder, no file deleted");
    }
    if let Some(folder) = &folder {
        remove(folder, true)?;
        remove(Path::new(&format!("{}.meta", folder.display())), false)?;
    }
    let volumes = if delete_source_archive && !refused {
        source_archive(&download)
            .map(|a| archive_volumes(&a))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    for volume in volumes {
        if let Err(error) = remove(&volume, false) {
            log::error!("[deleteGameFolder] Failed to delete source archive {error}");
        }
    }
    let _ = db.delete_in(keys::DOWNLOADS, id);
    // the layout forgets it
    let downloads = layout::all(db);
    layout::remove(db, id, &downloads);

    let _ = hydra_core::library_actions::update_game_record(db, id, |game| {
        game.insert("installerSizeInBytes".into(), Value::Null);
        let executable = game
            .get("executablePath")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let removed =
            executable.is_empty() || folder.as_ref().is_none_or(|f| is_within(&executable, f));
        if removed {
            game.insert("executablePath".into(), Value::Null);
            game.insert("installedSizeInBytes".into(), Value::Null);
        }
        if let (Some(folder), Some(discs)) = (
            &folder,
            game.get("discs").and_then(Value::as_array).cloned(),
        ) {
            let remaining: Vec<Value> = discs
                .iter()
                .filter(|d| {
                    !d.get("path")
                        .and_then(Value::as_str)
                        .is_some_and(|p| is_within(p, folder))
                })
                .cloned()
                .collect();
            if remaining.len() != discs.len() {
                let selected = game
                    .get("selectedDiscPath")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let keeps = remaining
                    .iter()
                    .any(|d| d.get("path").and_then(Value::as_str) == selected.as_deref());
                game.insert("discs".into(), Value::Array(remaining));
                if !keeps {
                    game.insert("selectedDiscPath".into(), Value::Null);
                }
                // TODO(classics): refresh the RetroArch library stats
            }
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `<root>/home/downloads`, with a file beside the downloads folder that
    /// must survive.
    fn tree(name: &str) -> (PathBuf, PathBuf, Db) {
        let root =
            std::env::temp_dir().join(format!("hydra-removal-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let downloads = root.join("home").join("downloads");
        std::fs::create_dir_all(downloads.join("a")).unwrap();
        std::fs::create_dir_all(root.join("elsewhere")).unwrap();
        for file in ["home/keep", "home/downloads/keep", "elsewhere/keep"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        let db = Db::open(root.join("db")).unwrap();
        (root, downloads, db)
    }

    fn delete(db: &Db, downloads: &Path, folder: &str) {
        let download = json!({
            "downloadPath": downloads.to_string_lossy(),
            "folderName": folder,
            "sourceArchiveName": "keep",
        });
        db.put_in(keys::DOWNLOADS, "steam:1", &download).unwrap();
        delete_game_folder(db, "steam:1", folder != "game").unwrap();
        assert!(
            db.get_in::<Value>(keys::DOWNLOADS, "steam:1").is_none(),
            "{folder}: the record stays"
        );
    }

    #[test]
    fn a_folder_name_outside_the_downloads_folder_deletes_nothing() {
        let (root, downloads, db) = tree("outside");
        let absolute = root.join("elsewhere").to_string_lossy().into_owned();
        for folder in ["..", ".", "./", "a/..", "a/../..", absolute.as_str()] {
            delete(&db, &downloads, folder);
            for file in ["home/keep", "home/downloads/keep", "elsewhere/keep"] {
                assert!(root.join(file).exists(), "{folder}: {file} is gone");
            }
        }
        drop(db);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_download_s_own_files_are_deleted() {
        let (root, downloads, db) = tree("inside");
        std::fs::create_dir_all(downloads.join("game/data")).unwrap();
        std::fs::write(downloads.join("game.meta"), "x").unwrap();
        delete(&db, &downloads, "game");
        std::fs::write(downloads.join("rom.iso"), "x").unwrap();
        delete(&db, &downloads, "rom.iso");
        for gone in ["game", "game.meta", "rom.iso"] {
            assert!(!downloads.join(gone).exists(), "{gone} stays");
        }
        assert!(root.join("home/keep").exists());
        drop(db);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_path_needs_a_downloads_folder() {
        let download = json!({ "folderName": "game" });
        assert_eq!(folder_path(download.as_object().unwrap()), None);
    }
}

#[cfg(test)]
mod properties {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// F-001: a name from a source or server never leaves, or is, the
        /// downloads folder.
        #[test]
        fn a_download_name_stays_inside(parts in prop::collection::vec(
            prop_oneof![Just("."), Just(".."), Just(""), Just("/"), Just("a"), Just("b c")],
            0..8,
        ), slash in any::<bool>()) {
            let base = Path::new("/home/u/downloads");
            let name = parts.join(if slash { "/" } else { "" });
            if let Some(path) = inside(base, Path::new(&name)) {
                prop_assert!(path.starts_with(base));
                prop_assert!(path.components().count() > base.components().count());
                prop_assert!(!path.components().any(|c| c == Component::ParentDir));
            }
        }
    }
}

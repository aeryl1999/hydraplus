//! First run: copy the Electron app's data into Hydra's folder.
//!
//! Users who switch keep their library, downloads, preferences, session and
//! UI state without doing anything. The Electron app's database is only read
//! (copied without its `LOCK`), so the Electron app keeps working.

use std::path::{Path, PathBuf};

use crate::local_storage::{self, copy_dir_without_lock};
use crate::{Db, Error, Result, keys};

/// What [`open_or_import`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Hydra's database already existed.
    Existing,
    /// Copied from the Electron app's `<userData>/<db name>`.
    Imported {
        from: PathBuf,
        local_storage_entries: usize,
    },
    /// No Electron data found: a fresh install.
    Fresh,
}

fn has_data(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ext| ext == "ldb" || ext == "log")
        })
    })
}

/// Only the user reads Hydra's data: it holds sign-in tokens.
fn make_private(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| Error(format!("{}: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // a file system without permissions (exFAT) still works
        if let Err(error) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
            log::warn!("hydra-db: {} stays readable: {error}", dir.display());
        }
    }
    Ok(())
}

/// Opens `<native>/<db name>`, importing from `<electron>/<db name>` first
/// when Hydra has no database yet.
pub fn open_or_import(
    native_dir: &Path,
    electron_dir: Option<&Path>,
    db_name: &str,
) -> Result<(Db, Origin)> {
    make_private(native_dir)?;
    let target = native_dir.join(db_name);
    if target.join("CURRENT").exists() || has_data(&target) {
        return Ok((Db::open(&target)?, Origin::Existing));
    }

    let source = electron_dir.map(|dir| dir.join(db_name));
    let Some(source) = source.filter(|s| s.join("CURRENT").exists()) else {
        return Ok((Db::open(&target)?, Origin::Fresh));
    };

    // Copy into a temporary folder and rename, so a crash mid-copy never
    // leaves a half-imported database that would be taken as "Existing".
    let staging = native_dir.join(format!("{db_name}.importing"));
    let _ = std::fs::remove_dir_all(&staging);
    copy_dir_without_lock(&source, &staging)?;
    std::fs::rename(&staging, &target).map_err(|e| Error(format!("{}: {e}", target.display())))?;
    let db = Db::open(&target)?;

    let mut local_storage_entries = 0;
    if let Some(electron_dir) = electron_dir {
        let dir = electron_dir.join("Local Storage").join("leveldb");
        if dir.exists() {
            // The Electron app's packaged builds load `file://`, its development
            // builds `http://localhost:5173`.
            for origin in ["file://", "http://localhost:5173"] {
                match local_storage::read(&dir, origin) {
                    Ok(entries) if !entries.is_empty() => {
                        for (key, value) in &entries {
                            db.put_in(keys::LOCAL_STORAGE, key, value)?;
                        }
                        local_storage_entries = entries.len();
                        break;
                    }
                    Ok(_) => {}
                    Err(err) => log::info!("hydra-db: localStorage import ({origin}): {err}"),
                }
            }
        }
    }

    Ok((
        db,
        Origin::Imported {
            from: source,
            local_storage_entries,
        },
    ))
}

#[cfg(all(test, unix))]
mod properties {
    use super::*;
    use proptest::prelude::*;
    use std::os::unix::fs::PermissionsExt;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// F-005: however open the data folder was, only the user reads it.
        #[test]
        fn the_data_folder_ends_private(mode in 0u32..0o1000) {
            let dir = std::env::temp_dir()
                .join(format!("hydra-private-{}-{mode}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            make_private(&dir).unwrap();
            let now = std::fs::metadata(&dir).unwrap().permissions().mode();
            prop_assert_eq!(now & 0o777, 0o700);
            std::fs::remove_dir(&dir).unwrap();
        }
    }
}

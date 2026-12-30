use super::prefix;
use hydra_db::{Db, keys};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

type Create<'a> = &'a mut dyn FnMut(&Path, Option<&Path>) -> Result<(), String>;

pub fn state_path() -> Option<PathBuf> {
    Some(hydra_db::paths::native_user_data()?.join("wine-manager.json"))
}

pub fn restore_deleted_game_prefix(db: &Db, shop: &str, object_id: &str) -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Ok(());
    }
    let Some(state) = state_path() else {
        return Ok(());
    };
    let key = format!("{shop}:{object_id}");
    let game: Option<Value> = db.get_in(keys::GAMES, &key);
    let prefs: Option<Value> = db.get(keys::USER_PREFERENCES);
    let game = game.as_ref().and_then(Value::as_object);
    let prefs = prefs.as_ref().and_then(Value::as_object);
    let proton_log = crate::proton_log_enabled(game, prefs);
    restore_for_game(&state, game, prefs, object_id, &mut |prefix, proton| {
        crate::umu::prepare_prefix(prefix, proton, Some(object_id), Some(&key), proton_log)
    })
    .map(drop)
}

pub fn restore_deleted_prefix(
    prefix: &Path,
    proton: Option<&Path>,
    object_id: &str,
    key: &str,
) -> Result<(), String> {
    let Some(state) = state_path() else {
        return Ok(());
    };
    restore(&state, prefix, &mut |prefix| {
        crate::umu::prepare_prefix(prefix, proton, Some(object_id), Some(key), false)
    })
    .map(drop)
}

static HELD: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub struct Hold(PathBuf);

impl Drop for Hold {
    fn drop(&mut self) {
        held().retain(|path| *path != self.0);
    }
}

fn held() -> MutexGuard<'static, Vec<PathBuf>> {
    HELD.lock().unwrap_or_else(|error| error.into_inner())
}

pub fn hold(prefix: &Path) -> Option<Hold> {
    let mut all = held();
    if all.iter().any(|path| path == prefix) {
        return None;
    }
    all.push(prefix.to_path_buf());
    Some(Hold(prefix.to_path_buf()))
}

fn restore_for_game(
    state: &Path,
    game: Option<&Map<String, Value>>,
    prefs: Option<&Map<String, Value>>,
    object_id: &str,
    create: Create,
) -> Result<bool, String> {
    let context = crate::compatibility_context(game, prefs, object_id);
    let Some(prefix) = context.wine_prefix else {
        return Ok(false);
    };
    restore(state, &prefix, &mut |prefix| {
        create(prefix, context.proton_path.as_deref())
    })
}

fn restore(
    state: &Path,
    prefix: &Path,
    create: &mut dyn FnMut(&Path) -> Result<(), String>,
) -> Result<bool, String> {
    if held().iter().any(|path| path == prefix) {
        return Err("the Wine prefix is being changed in Wine Manager".into());
    }
    prefix::restore_pending(prefix, state, create)
        .map_err(|error| format!("restoring the deleted Wine prefix: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wine_manager::prefix::{self, Target};
    use serde_json::json;

    const SAVE: &str = "drive_c/users/steamuser/save";

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hydra-wine-launch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn deleted_prefix(dir: &Path) -> (PathBuf, PathBuf) {
        let prefix = dir.join("real/prefix");
        std::fs::create_dir_all(prefix.join(SAVE).parent().unwrap()).unwrap();
        std::fs::write(prefix.join(SAVE), "level 7").unwrap();
        for registry in ["user.reg", "system.reg"] {
            std::fs::write(prefix.join(registry), "WINE REGISTRY Version 2\n").unwrap();
        }
        let state = dir.join("state.json");
        let target = Target {
            prefix: &prefix,
            home: &dir.join("home"),
            fresh: None,
            backups: &dir.join("backups"),
        };
        prefix::delete(&target, &state).unwrap();
        (prefix, state)
    }

    fn create(prefix: &Path) -> Result<(), String> {
        std::fs::create_dir_all(prefix.join("drive_c")).map_err(|e| e.to_string())
    }

    #[test]
    fn launching_a_game_restores_its_deleted_prefix() {
        let dir = scratch("restores");
        let (prefix, state) = deleted_prefix(&dir);
        std::os::unix::fs::symlink(dir.join("real"), dir.join("alias")).unwrap();
        let proton = dir.join("proton");
        std::fs::create_dir_all(&proton).unwrap();
        std::fs::write(proton.join("proton"), "").unwrap();
        std::fs::write(proton.join("toolmanifest.vdf"), "").unwrap();
        let game = json!({
            "winePrefixPath": dir.join("alias/prefix"),
            "protonPath": proton,
        });
        let mut made = Vec::new();

        let restored = restore_for_game(&state, game.as_object(), None, "10", &mut |at, with| {
            made.push((at.to_path_buf(), with.map(Path::to_path_buf)));
            create(at)
        });

        assert_eq!(restored, Ok(true));
        assert_eq!(made, [(prefix.clone(), Some(proton))]);
        assert_eq!(
            std::fs::read_to_string(prefix.join(SAVE)).unwrap(),
            "level 7"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_waits_while_its_prefix_is_being_changed() {
        let dir = scratch("held");
        let prefix = dir.join("prefix");
        let held = hold(&prefix).unwrap();

        assert!(hold(&prefix).is_none());
        let launched = restore(&dir.join("state.json"), &prefix, &mut |_| Ok(()));
        assert!(launched.is_err());

        drop(held);
        let launched = restore(&dir.join("state.json"), &prefix, &mut |_| Ok(()));
        assert_eq!(launched, Ok(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launching_another_game_leaves_the_backup_waiting() {
        let dir = scratch("waiting");
        let (_, state) = deleted_prefix(&dir);
        let game = json!({ "winePrefixPath": dir.join("other") });

        let restored = restore_for_game(&state, game.as_object(), None, "11", &mut |_, _| {
            panic!("nothing should be created")
        });

        assert_eq!(restored, Ok(false));
        assert_eq!(prefix::pending(&state).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

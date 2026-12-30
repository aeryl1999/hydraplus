use std::path::{Path, PathBuf};

use hydra_db::{Db, keys};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

const SOUVENIRS: &str = "hydraplus-souvenirs";
const BANNER: &str = "banner";
const AVATAR: &str = "avatar";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Souvenir {
    pub game: String,
    pub title: String,
    pub achievements: Vec<String>,
    pub path: PathBuf,
    pub captured_at: i64,
}

pub fn folder() -> PathBuf {
    hydra_db::paths::native_user_data()
        .unwrap_or_default()
        .join("profile")
}

pub fn store_banner(dir: &Path, source: &Path) -> std::io::Result<PathBuf> {
    store(dir, BANNER, source)
}

pub fn banner(dir: &Path) -> Option<PathBuf> {
    stored(dir, BANNER)
}

pub fn remove_banner(dir: &Path) {
    remove(dir, BANNER);
}

pub fn store_avatar(dir: &Path, source: &Path, server_url: &str) -> std::io::Result<()> {
    store(dir, AVATAR, source)?;
    std::fs::write(dir.join("avatar-url"), server_url)
}

pub fn avatar(dir: &Path, server_url: &str) -> Option<PathBuf> {
    let kept = std::fs::read_to_string(dir.join("avatar-url")).ok()?;
    stored(dir, AVATAR).filter(|_| kept == server_url)
}

pub fn remove_avatar(dir: &Path) {
    remove(dir, AVATAR);
    let _ = std::fs::remove_file(dir.join("avatar-url"));
}

fn files(dir: &Path, stem: &str) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(move |path| path.file_stem().is_some_and(|s| s == stem))
}

fn stored(dir: &Path, stem: &str) -> Option<PathBuf> {
    files(dir, stem).next()
}

fn remove(dir: &Path, stem: &str) {
    for path in files(dir, stem) {
        let _ = std::fs::remove_file(path);
    }
}

fn store(dir: &Path, stem: &str, source: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let extension = source
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("img")
        .to_ascii_lowercase();
    let passing = dir.join(format!("incoming-{stem}"));
    std::fs::copy(source, &passing)?;
    let path = dir.join(format!("{stem}.{extension}"));
    std::fs::rename(passing, &path)?;
    for old in files(dir, stem).filter(|old| *old != path) {
        let _ = std::fs::remove_file(old);
    }
    Ok(path)
}

fn count(game: Option<&Value>, key: &str) -> u64 {
    game.and_then(|g| g.get(key))
        .and_then(Value::as_f64)
        .map_or(0, |n| n as u64)
}

pub fn apply_counts(db: &Db, games: &mut [Value]) {
    for game in games {
        let text = |key| game.get(key).and_then(Value::as_str).unwrap_or_default();
        let key = keys::game(text("shop"), text("objectId"));
        let Some(local) = db.get_in::<Value>(keys::GAMES, &key) else {
            continue;
        };
        let Some(row) = game.as_object_mut() else {
            continue;
        };
        for field in ["achievementCount", "unlockedAchievementCount"] {
            raise(row, field, count(Some(&local), field));
        }
    }
}

fn raise(row: &mut Map<String, Value>, field: &str, local: u64) {
    if local > row.get(field).and_then(Value::as_f64).unwrap_or(0.0) as u64 {
        row.insert(field.into(), local.into());
    }
}

pub fn sort_by_achievements(games: &mut [Value]) {
    games.sort_by_key(|game| std::cmp::Reverse(count(Some(game), "unlockedAchievementCount")));
}

pub fn add_souvenir(db: &Db, souvenir: &Souvenir) -> Result<(), hydra_db::Error> {
    db.put_in(SOUVENIRS, &souvenir.path.to_string_lossy(), souvenir)
}

pub fn souvenirs(db: &Db) -> Vec<Souvenir> {
    let mut all: Vec<Souvenir> = db
        .entries::<Souvenir>(SOUVENIRS)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, souvenir)| souvenir)
        .filter(|souvenir| souvenir.path.is_file())
        .collect();
    all.sort_by_key(|souvenir| std::cmp::Reverse(souvenir.captured_at));
    all
}

pub fn remove_souvenir(db: &Db, path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = db.delete_in(SOUVENIRS, &path.to_string_lossy());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steam_import::temp_db;
    use proptest::prelude::*;
    use serde_json::json;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hydra-local-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn picture(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn a_new_banner_replaces_the_old_one_and_survives_the_original() {
        let (source, dir) = (folder("src"), folder("banner"));
        assert_eq!(banner(&dir), None);
        store_banner(&dir, &picture(&source, "a.PNG", b"a")).unwrap();
        let second = picture(&source, "b.gif", b"b");
        store_banner(&dir, &second).unwrap();
        std::fs::remove_file(second).unwrap();
        let kept = banner(&dir).unwrap();
        assert_eq!(std::fs::read(&kept).unwrap(), b"b");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        remove_banner(&dir);
        assert_eq!(banner(&dir), None);
    }

    #[test]
    fn a_banner_that_cannot_be_read_keeps_the_old_one() {
        let (source, dir) = (folder("src"), folder("keep"));
        store_banner(&dir, &picture(&source, "a.png", b"a")).unwrap();
        assert!(store_banner(&dir, &source.join("missing.png")).is_err());
        assert_eq!(std::fs::read(banner(&dir).unwrap()).unwrap(), b"a");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn the_last_banner_that_could_be_stored_is_always_there(
            attempts in prop::collection::vec((0usize..3, 0usize..3, any::<u8>()), 1..12)
        ) {
            let (source, dir) = (folder("src"), folder("last"));
            let blocked = dir.join("incoming-banner");
            let mut last = None;
            for (extension, fault, byte) in attempts {
                let name = ["a.png", "a.gif", "a.webp"][extension];
                let chosen = picture(&source, name, &[byte]);
                match fault {
                    0 => last = Some(vec![byte]),
                    1 => std::fs::remove_file(&chosen).unwrap(),
                    _ => std::fs::create_dir(&blocked).unwrap(),
                }
                prop_assert_eq!(store_banner(&dir, &chosen).is_ok(), fault == 0);
                let _ = std::fs::remove_dir(&blocked);
                prop_assert_eq!(files(&dir, BANNER).count(), usize::from(last.is_some()));
                prop_assert_eq!(banner(&dir).map(|path| std::fs::read(path).unwrap()), last.clone());
            }
            std::fs::remove_dir_all(source).unwrap();
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn the_avatar_shows_only_while_the_account_keeps_that_picture() {
        let (source, dir) = (folder("src"), folder("avatar"));
        store_avatar(
            &dir,
            &picture(&source, "a.gif", b"a"),
            "https://cdn/still.webp",
        )
        .unwrap();
        assert!(avatar(&dir, "https://cdn/still.webp").is_some());
        assert_eq!(avatar(&dir, "https://cdn/changed-on-the-web.webp"), None);
        remove_avatar(&dir);
        assert_eq!(avatar(&dir, "https://cdn/still.webp"), None);
    }

    #[test]
    fn counts_come_from_the_local_library_and_never_shrink() {
        let db = temp_db("local-counts");
        db.put_in(
            keys::GAMES,
            &keys::game("steam", "1"),
            &json!({"achievementCount": 10, "unlockedAchievementCount": 4}),
        )
        .unwrap();
        db.put_in(
            keys::GAMES,
            &keys::game("steam", "3"),
            &json!({"achievementCount": 6, "unlockedAchievementCount": 9}),
        )
        .unwrap();
        let mut games = vec![
            json!({"shop": "steam", "objectId": "1", "achievementCount": 0}),
            json!({"shop": "steam", "objectId": "2", "achievementCount": 5, "unlockedAchievementCount": 3}),
            json!({"shop": "steam", "objectId": "3", "achievementCount": 8, "unlockedAchievementCount": 7}),
        ];
        apply_counts(&db, &mut games);
        assert_eq!(games[0]["achievementCount"], json!(10));
        assert_eq!(games[0]["unlockedAchievementCount"], json!(4));
        assert_eq!(games[1]["achievementCount"], json!(5));
        assert_eq!(games[1]["unlockedAchievementCount"], json!(3));
        assert_eq!(games[2]["achievementCount"], json!(8));
        assert_eq!(games[2]["unlockedAchievementCount"], json!(9));
    }

    proptest! {
        #[test]
        fn sorting_by_achievements_is_descending_and_loses_nothing(
            counts in prop::collection::vec(0u32..50, 0..40)
        ) {
            let mut games: Vec<Value> = counts
                .iter()
                .map(|n| json!({"unlockedAchievementCount": n}))
                .collect();
            sort_by_achievements(&mut games);
            let sorted: Vec<u64> = games
                .iter()
                .map(|g| g["unlockedAchievementCount"].as_u64().unwrap())
                .collect();
            let mut expected: Vec<u64> = counts.iter().map(|&n| n as u64).collect();
            expected.sort_unstable_by(|a, b| b.cmp(a));
            prop_assert_eq!(sorted, expected);
        }
    }

    #[test]
    fn souvenirs_are_listed_newest_first_without_the_missing_files() {
        let db = temp_db("local-souvenirs");
        let dir = folder("shots");
        let souvenir = |name: &str, captured_at| Souvenir {
            game: "steam:1".into(),
            title: "Game".into(),
            achievements: vec!["First".into()],
            path: picture(&dir, name, b"x"),
            captured_at,
        };
        let (old, new, gone) = (souvenir("a", 1), souvenir("b", 2), souvenir("c", 3));
        for s in [&old, &new, &gone] {
            add_souvenir(&db, s).unwrap();
        }
        std::fs::remove_file(&gone.path).unwrap();
        assert_eq!(souvenirs(&db), vec![new.clone(), old.clone()]);
        remove_souvenir(&db, &new.path);
        assert!(!new.path.exists());
        assert_eq!(souvenirs(&db), vec![old]);
    }
}

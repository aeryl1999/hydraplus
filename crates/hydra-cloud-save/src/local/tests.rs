//! Two PCs with their own data folder and Wine prefix, sharing a save folder.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::*;

const EXE: &str = "game.exe";

struct Pc {
    ctx: Ctx,
    saves: PathBuf,
    prefix: PathBuf,
    running: Arc<AtomicBool>,
}

fn game() -> GameId {
    GameId::new("steam", "42")
}

fn prefix(root: &Path, user: &str) -> PathBuf {
    let prefix = root.join("prefix");
    for dir in ["dosdevices", "drive_c"] {
        std::fs::create_dir_all(prefix.join(dir)).unwrap();
    }
    for file in ["system.reg", "user.reg", "userdef.reg"] {
        std::fs::write(prefix.join(file), "").unwrap();
    }
    let profile = format!("[Volatile Environment] 1\n\"USERPROFILE\"=\"C:\\\\users\\\\{user}\"\n");
    std::fs::write(prefix.join("user.reg"), profile).unwrap();
    std::fs::create_dir_all(prefix.join("drive_c/users").join(user)).unwrap();
    prefix
}

fn pc(root: &Path, name: &str, user: &str) -> Pc {
    crate::cloud_save::http::ensure_crypto_provider();
    let root = root.join(name);
    let data = root.join("data");
    let rules = data.join("cloud-save-rules/steam");
    std::fs::create_dir_all(&rules).unwrap();
    std::fs::write(
        rules.join("42.json"),
        json!({
            "version": 1,
            "fetchedAt": chrono::Utc::now().timestamp_millis(),
            "document": {
                "formatVersion": 1, "shop": "steam", "objectId": "42", "revision": "1",
                "files": [
                    { "path": "<winAppData>/Game/saves", "tags": ["save"] },
                    { "path": "<winAppData>/Game/settings.ini", "tags": ["config"] },
                ],
            },
        })
        .to_string(),
    )
    .unwrap();
    let prefix = prefix(&root, user);
    let db = Arc::new(hydra_db::Db::open(root.join("db")).unwrap());
    db.put_in(
        hydra_db::keys::GAMES,
        "steam:42",
        &json!({
            "title": "Game", "executablePath": EXE,
            "winePrefixPath": prefix.to_string_lossy(),
        }),
    )
    .unwrap();
    let running = Arc::new(AtomicBool::new(false));
    let flag = running.clone();
    let ctx = Ctx {
        api: Arc::new(hydra_core::api::HydraApi::new(
            db.clone(),
            reqwest::blocking::Client::new(),
        )),
        db,
        user_data: data,
        temp_dir: std::env::temp_dir(),
        is_game_running: Box::new(move |_| flag.load(Ordering::SeqCst)),
        emit: Box::new(|_| {}),
    };
    let saves = prefix
        .join("drive_c/users")
        .join(user)
        .join("AppData/Roaming/Game");
    std::fs::create_dir_all(saves.join("saves")).unwrap();
    Pc {
        ctx,
        saves,
        prefix,
        running,
    }
}

impl Pc {
    fn write(&self, name: &str, content: &str) {
        let path = self.saves.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.saves.join(name)).ok()
    }

    /// Plays: the launch must be free to go, then the game writes and closes.
    fn play(&self, content: &str) {
        assert_eq!(self.launch(), Launch::Ready);
        self.write("saves/slot1.sav", content);
        self.close();
    }

    fn close(&self) -> Taken {
        take_automatic(&self.ctx, &game(), Cause::Closed).unwrap()
    }

    fn launch(&self) -> Launch {
        before_launch(&self.ctx, &game(), EXE, &PreparedPrefix::default()).unwrap()
    }

    fn choose(&self, id: Option<&str>) {
        choose(&self.ctx, &game(), EXE, &PreparedPrefix::default(), id).unwrap();
    }

    fn list(&self) -> Vec<Entry> {
        list(&self.ctx, &game()).unwrap()
    }
}

struct Root(PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn two_pcs() -> (Root, Pc, Pc) {
    let root = std::env::temp_dir().join(format!("hydraplus-saves-{}", uuid::Uuid::new_v4()));
    let (desktop, deck) = (pc(&root, "desktop", "steamuser"), pc(&root, "deck", "deck"));
    let shared = root.join("shared");
    use_folder(&desktop.ctx, &shared, true).unwrap();
    use_folder(&deck.ctx, &shared, false).unwrap();
    (Root(root), desktop, deck)
}

#[test]
fn counts_the_save_bytes_without_taking_a_snapshot() {
    let (_root, desktop, _deck) = two_pcs();
    std::fs::write(desktop.saves.join("saves/one.sav"), "1234567").unwrap();

    let found = save_files(&desktop.ctx, &game()).unwrap();

    let bytes: u64 = found.iter().map(|(_, size)| size).sum();
    assert_eq!(bytes, 7);
    assert!(found
        .iter()
        .all(|(path, _)| path.ends_with("saves/one.sav")));
    assert!(list(&desktop.ctx, &game()).unwrap().is_empty());
}

#[test]
fn a_save_goes_from_one_prefix_to_the_other() {
    let (_root, desktop, deck) = two_pcs();
    desktop.write("settings.ini", "4k");
    desktop.play("one");
    let entries = desktop.list();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].snapshot.files.len(), 1, "no settings files");
    assert!(matches!(desktop.close(), Taken::Unchanged));

    deck.write("settings.ini", "800p");
    deck.play("two, on the deck");
    assert_eq!(desktop.launch(), Launch::Ready);
    assert_eq!(
        desktop.read("saves/slot1.sav").as_deref(),
        Some("two, on the deck")
    );
    assert_eq!(desktop.read("settings.ini").as_deref(), Some("4k"));
    // going on from it replaces it
    desktop.play("three");
    assert_eq!(store::heads(&desktop.list()).len(), 1);
}

#[test]
fn saves_played_apart_are_asked_about_once() {
    let (_root, desktop, deck) = two_pcs();
    desktop.play("start");
    assert_eq!(deck.launch(), Launch::Ready);
    // both play on from the same save
    desktop.write("saves/slot1.sav", "desktop");
    deck.write("saves/slot1.sav", "deck");
    desktop.close();
    deck.close();
    let Launch::Choose(sides) = desktop.launch() else {
        panic!("not asked");
    };
    assert_eq!(sides.len(), 2);
    assert_eq!(sides[0].id, None);
    assert_eq!(
        desktop.read("saves/slot1.sav").as_deref(),
        Some("desktop"),
        "nothing changes before the answer"
    );
    desktop.choose(sides[1].id.as_deref());
    assert_eq!(desktop.read("saves/slot1.sav").as_deref(), Some("deck"));
    assert_eq!(desktop.launch(), Launch::Ready);
    assert_eq!(deck.launch(), Launch::Ready);
    // the save not picked is still there
    let desktops = desktop.list().into_iter().find(|e| {
        e.snapshot.hash != desktop.list()[0].snapshot.hash && !e.snapshot.files.is_empty()
    });
    assert!(desktops.is_some());
}

#[test]
fn keeping_this_pcs_save_settles_it_too() {
    let (_root, desktop, deck) = two_pcs();
    desktop.write("saves/slot1.sav", "desktop");
    deck.write("saves/slot1.sav", "deck");
    desktop.close();
    deck.close();
    assert!(matches!(deck.launch(), Launch::Choose(_)));
    deck.choose(None);
    assert_eq!(deck.read("saves/slot1.sav").as_deref(), Some("deck"));
    assert_eq!(deck.launch(), Launch::Ready);
    // the desktop hasn't played since: it follows
    assert_eq!(desktop.launch(), Launch::Ready);
    assert_eq!(desktop.read("saves/slot1.sav").as_deref(), Some("deck"));
}

#[test]
fn a_restore_brings_back_exactly_that_save() {
    let (_root, desktop, _deck) = two_pcs();
    desktop.write("mods/big.pak", "mod");
    desktop.play("one");
    let first = desktop.list()[0].snapshot.id.clone();
    desktop.write("saves/slot1.sav", "two");
    desktop.write("saves/slot2.sav", "new slot");
    desktop.write("settings.ini", "4k");

    desktop.running.store(true, Ordering::SeqCst);
    assert!(restore(&desktop.ctx, &game(), &first)
        .unwrap_err()
        .is("local_saves_game_running"));
    desktop.running.store(false, Ordering::SeqCst);

    assert_eq!(restore(&desktop.ctx, &game(), &first).unwrap(), 0);
    assert_eq!(desktop.read("saves/slot1.sav").as_deref(), Some("one"));
    assert_eq!(desktop.read("saves/slot2.sav"), None);
    assert_eq!(desktop.read("settings.ini").as_deref(), Some("4k"));
    assert_eq!(desktop.read("mods/big.pak").as_deref(), Some("mod"));
    // what was replaced is a snapshot of its own, never pruned
    let entries = desktop.list();
    let before = &entries[0];
    assert_eq!(before.snapshot.kind, Kind::BeforeRestore);
    assert!(before.snapshot.restoring.is_some() && !before.prunable());
    restore(&desktop.ctx, &game(), &before.snapshot.id).unwrap();
    assert_eq!(desktop.read("saves/slot1.sav").as_deref(), Some("two"));
    assert_eq!(desktop.read("saves/slot2.sav").as_deref(), Some("new slot"));
}

#[test]
fn saves_gone_with_the_prefix_are_offered_back() {
    let (_root, desktop, _deck) = two_pcs();
    desktop.play("one");
    std::fs::remove_dir_all(&desktop.prefix).unwrap();
    prefix(desktop.prefix.parent().unwrap(), "steamuser");
    let Launch::Missing(side) = desktop.launch() else {
        panic!("not noticed");
    };
    assert!(
        matches!(desktop.close(), Taken::NoSaves),
        "no empty snapshot"
    );
    desktop.choose(None);
    assert_eq!(desktop.launch(), Launch::Ready, "starting over is fine");
    desktop.choose(side.id.as_deref());
    assert_eq!(desktop.read("saves/slot1.sav").as_deref(), Some("one"));
}

#[test]
fn a_snapshot_still_arriving_is_waited_for() {
    let (_root, desktop, deck) = two_pcs();
    desktop.play("one");
    let store = open(&deck.ctx).unwrap().unwrap();
    let files = store.game_dir(&game()).join("files");
    let file = std::fs::read_dir(&files).unwrap().next().unwrap().unwrap();
    let bytes = std::fs::read(file.path()).unwrap();
    std::fs::remove_file(file.path()).unwrap();
    assert!(matches!(deck.launch(), Launch::Arriving(_)));
    std::fs::write(file.path(), bytes).unwrap();
    assert_eq!(deck.launch(), Launch::Ready);
    assert_eq!(deck.read("saves/slot1.sav").as_deref(), Some("one"));
}

#[test]
fn the_limit_and_the_exclusions_apply() {
    let (_root, desktop, _deck) = two_pcs();
    update_game(&desktop.ctx, &game(), |g| {
        g.set_keep(Some(Keep {
            recent: 2,
            periods: [0; 5],
        }));
        g.exclude = vec!["*.log".into(), "Mods/*".into()];
    })
    .unwrap();
    desktop.write("saves/debug.log", "noise");
    desktop.write("saves/mods/a/b.pak", "mod");
    take(&desktop.ctx, &game()).ok();
    for n in 0..4 {
        desktop.play(&format!("save {n}"));
    }
    let entries = desktop.list();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.snapshot.files.len() == 1));
    take(&desktop.ctx, &game()).unwrap();
    desktop.play("save 5");
    desktop.play("save 6");
    let kinds: Vec<Kind> = desktop.list().iter().map(|e| e.snapshot.kind).collect();
    assert_eq!(kinds, [Kind::Automatic, Kind::Automatic, Kind::Manual]);
}

#[test]
fn a_pc_prunes_its_own_snapshots_only() {
    let (_root, desktop, deck) = two_pcs();
    deck.play("one");
    deck.play("two");
    update_settings(&desktop.ctx, |s| {
        s.set_keep(Keep {
            recent: 1,
            periods: [0; 5],
        })
    })
    .unwrap();
    desktop.play("three");
    desktop.play("four");
    let of = |pc: &Pc| {
        let device = settings(&pc.ctx).device;
        let own = |e: &&Entry| e.snapshot.device == device;
        desktop.list().iter().filter(own).count()
    };
    assert_eq!((of(&desktop), of(&deck)), (1, 2));
}

#[test]
fn a_limit_from_1_0_0_stays_and_gets_the_timeline() {
    let old = r#"{"limit":50,"games":{"steam:42":{"limit":0},"steam:7":{}}}"#;
    let settings: Settings = serde_json::from_str(old).unwrap();
    let keep = |recent| Keep {
        recent,
        periods: Keep::STANDARD.periods,
    };
    assert_eq!(settings.keep_of(&GameId::new("steam", "7")), keep(50));
    assert_eq!(settings.keep_of(&game()), keep(0));
    assert_eq!(keep(0).most(), None);
    assert_eq!(Keep::STANDARD.most(), Some(46));
}

#[test]
fn a_snapshot_cannot_write_outside_the_games_own_locations() {
    let (_root, desktop, _deck) = two_pcs();
    desktop.play("one");
    let store = open(&desktop.ctx).unwrap().unwrap();
    let mut forged = desktop.list()[0].snapshot.clone();
    forged.id = "zzz".into();
    for (raw, relative) in [
        ("<winAppData>/Game/saves", "../../../evil"),
        ("<home>/.config/autostart", "evil.desktop"),
        ("/tmp", "evil"),
    ] {
        forged.files[0].raw_path = raw.into();
        forged.files[0].relative_path = relative.into();
        store.put_snapshot(&game(), &forged).unwrap();
        assert!(
            restore(&desktop.ctx, &game(), "zzz").is_err(),
            "{raw} {relative}"
        );
        assert_eq!(desktop.read("saves/slot1.sav").as_deref(), Some("one"));
    }
}

#[test]
fn the_timer_is_30_minutes_unless_set_and_off_with_automatic_snapshots() {
    // a file written before there was a timer has it too
    let mut settings: Settings = serde_json::from_str(r#"{"limit":3}"#).unwrap();
    assert_eq!(settings.timer_of(&game()), 30);
    settings.timer = 15;
    assert_eq!(settings.timer_of(&game()), 15);
    let own = settings.games.entry(game().level_key()).or_default();
    own.timer = Some(60);
    assert_eq!(settings.timer_of(&game()), 60);
    settings.games.get_mut(&game().level_key()).unwrap().off = true;
    assert_eq!(settings.timer_of(&game()), 0);
}

#[test]
fn a_running_game_is_due_each_time_its_interval_has_passed() {
    let mut since = std::collections::HashMap::new();
    let games = vec!["steam:42".to_string()];
    let start = std::time::Instant::now();
    let at = |minutes: u64| start + std::time::Duration::from_secs(minutes * 60);
    let mut ask =
        |minutes, running: &[String], every| due(&mut since, running, at(minutes), |_| every);
    assert!(ask(0, &games, 30).is_empty(), "it has only just started");
    assert!(ask(29, &games, 30).is_empty());
    assert_eq!(ask(30, &games, 30), games);
    assert!(ask(31, &games, 30).is_empty(), "the count starts again");
    assert!(ask(90, &games, 0).is_empty(), "off");
    assert!(ask(91, &[], 30).is_empty(), "closed");
    assert!(
        ask(200, &games, 30).is_empty(),
        "a new session counts from its start"
    );
}

mod properties {
    use super::super::store::{self, Entry, Keep, Kind, Note, Snapshot, Store};
    use crate::model::{GameId, SnapshotFile};
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    fn snapshot(n: u64, kind: Kind, device: &str, files: Vec<SnapshotFile>) -> Snapshot {
        Snapshot {
            format: 1,
            id: format!("{n:04}"),
            created_at: at(n as i64 * 40).to_rfc3339(),
            kind,
            cause: None,
            restoring: None,
            device: device.into(),
            device_name: device.into(),
            seen: BTreeMap::from([(device.to_string(), n + 1)]),
            shop: "steam".into(),
            object_id: "1".into(),
            title: String::new(),
            hash: String::new(),
            scanned: vec![],
            settings_files: false,
            exclude: vec![],
            variants: vec![],
            files,
        }
    }

    fn at(minutes: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2025, 11, 3, 18, 0, 0).unwrap() + Duration::minutes(minutes)
    }

    fn keep() -> impl Strategy<Value = Keep> {
        (1u32..6, prop::array::uniform5(0u32..5))
            .prop_map(|(recent, periods)| Keep { recent, periods })
    }

    fn history(gaps: &[i64]) -> Vec<Entry> {
        let mut minutes = 0;
        let mut entries: Vec<Entry> = gaps
            .iter()
            .enumerate()
            .map(|(n, gap)| {
                minutes += gap;
                let mut snapshot = snapshot(n as u64, Kind::Automatic, "pc", vec![]);
                snapshot.created_at = at(minutes).to_rfc3339();
                Entry {
                    snapshot,
                    note: Note::default(),
                    complete: true,
                }
            })
            .collect();
        entries.reverse();
        entries
    }

    fn ids(entries: &[Entry]) -> Vec<&str> {
        entries.iter().map(|e| e.snapshot.id.as_str()).collect()
    }

    fn digest(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(bytes))
    }

    fn kind() -> impl Strategy<Value = Kind> {
        prop_oneof![
            Just(Kind::Automatic),
            Just(Kind::Manual),
            Just(Kind::BeforeRestore)
        ]
    }

    proptest! {
        #[test]
        fn a_long_session_leaves_the_save_from_the_day_before(
            step in 1i64..60,
            count in 1usize..400,
            recent in 1u32..20,
            daily in 2u32..10,
        ) {
            let mut gaps = vec![180, 12 * 60];
            gaps.extend(vec![step; count.min((14 * 60 / step) as usize)]);
            let entries = history(&gaps);
            let keep = Keep { recent, periods: [0, daily, 0, 0, 0] };
            let gone = store::over_limit(&entries, "pc", &keep, &Utc);
            prop_assert!(!gone.contains(&entries.last().unwrap().snapshot.id));
        }

        #[test]
        fn pruning_as_it_goes_loses_nothing(
            gaps in prop::collection::vec(prop_oneof![1i64..90, 60i64..3000, 1000i64..90_000], 1..60),
            keep in keep(),
        ) {
            let all = history(&gaps);
            let mut left: Vec<Entry> = Vec::new();
            for entry in all.iter().rev() {
                left.insert(0, entry.clone());
                let gone = store::over_limit(&left, "pc", &keep, &Utc);
                left.retain(|e| !gone.contains(&e.snapshot.id));
            }
            let kept = store::kept(&all, "pc", &keep, &Utc);
            let mut whole = all.clone();
            whole.retain(|e| kept.contains_key(&e.snapshot.id));
            prop_assert_eq!(ids(&left), ids(&whole));
            prop_assert!(left.len() as u32 <= keep.most().unwrap());
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Whatever is deleted or pruned, every snapshot left gives back the
        /// bytes it was made from, and nothing the user made goes by itself.
        #[test]
        fn what_is_left_restores(
            made in prop::collection::vec(
                (kind(), any::<bool>(), any::<bool>(), prop::collection::vec(0u8..6, 1..4)),
                1..8,
            ),
            recent in 0u32..4,
            periods in prop::array::uniform5(0u32..2),
            deleted in any::<prop::sample::Index>(),
        ) {
            let root = std::env::temp_dir()
                .join(format!("hydraplus-prop-{}", uuid::Uuid::new_v4().simple()));
            let store = Store::create(&root).unwrap();
            let game = GameId::new("steam", "1");
            // compressible and not, with a shared block
            let content = |c: u8| {
                let mut bytes = vec![c; 3000];
                bytes.extend((0..u32::from(c) * 700).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8));
                bytes
            };
            for (n, (kind, keep, other_pc, contents)) in made.iter().enumerate() {
                let files = contents
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let bytes = content(*c);
                        let hash = digest(&bytes);
                        let source = root.join("source");
                        std::fs::write(&source, &bytes).unwrap();
                        assert!(store.put_file(&game, &source, &hash, bytes.len() as u64).unwrap());
                        SnapshotFile {
                            variant_id: "default".into(),
                            raw_path: "<root>".into(),
                            relative_path: format!("{i}.sav"),
                            hash,
                            size_bytes: bytes.len() as u64,
                            last_modified_at: String::new(),
                            state_metadata: None,
                        }
                    })
                    .collect();
                let device = if *other_pc { "deck" } else { "pc" };
                let s = snapshot(n as u64, *kind, device, files);
                store.put_snapshot(&game, &s).unwrap();
                store.put_note(&game, &s.id, &Note { text: String::new(), keep: *keep }).unwrap();
            }
            let entries = store.list(&game).unwrap().entries;
            let pruned = store::over_limit(&entries, "pc", &Keep { recent, periods }, &Utc);
            let heads: Vec<&str> = store::heads(&entries).iter().map(|e| e.snapshot.id.as_str()).collect();
            for e in &entries {
                if pruned.contains(&e.snapshot.id) {
                    prop_assert!(e.prunable() && !heads.contains(&e.snapshot.id.as_str()));
                    prop_assert_eq!(&e.snapshot.device, "pc");
                }
            }
            let mut gone = pruned;
            gone.push(entries[deleted.index(entries.len())].snapshot.id.clone());
            let mut unused = BTreeMap::new();
            store.remove(&game, &gone, "pc", &mut unused, 0).unwrap();
            store.remove(&game, &[], "pc", &mut unused, 100 * 86_400).unwrap();
            let left: Vec<Entry> = store.list(&game).unwrap().entries;
            prop_assert_eq!(left.len(), entries.iter().filter(|e| !gone.contains(&e.snapshot.id)).count());
            for e in &left {
                prop_assert!(e.complete);
                for f in &e.snapshot.files {
                    let out = root.join("out");
                    store.get_file(&game, &f.hash, f.size_bytes, &out).unwrap();
                    prop_assert_eq!(digest(&std::fs::read(out).unwrap()), f.hash.clone());
                }
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    }
}

mod exclusions {
    use super::super::{pattern_for, patterns};
    use proptest::prelude::*;
    use std::path::{Path, PathBuf};

    proptest! {
        /// What is picked is what is left out, whatever signs its name has.
        #[test]
        fn a_picked_path_excludes_exactly_itself(
            paths in prop::collection::vec(
                prop::collection::vec("[ab\\[\\]{}*?!,. -]{0,3}x", 1..4), 1..8),
            pick in any::<prop::sample::Index>(),
            depth in any::<prop::sample::Index>(),
        ) {
            // a name is a file or a folder, never both
            let relative: Vec<String> = paths
                .iter()
                .map(|p| format!("{}.sav", p.join("/")))
                .collect();
            let root = Path::new("/prefix/Saved");
            let files: Vec<(PathBuf, String)> =
                relative.iter().map(|r| (root.join(r), r.clone())).collect();
            let parts: Vec<&str> = relative[pick.index(relative.len())].split('/').collect();
            let depth = 1 + depth.index(parts.len());
            let chosen = parts[..depth].join("/");
            let folder = depth < parts.len();
            let pattern = pattern_for(&files, &root.join(&chosen), folder).unwrap();
            let set = patterns(std::slice::from_ref(&pattern)).unwrap();
            for r in &relative {
                let picked = Path::new(r).starts_with(&chosen);
                prop_assert_eq!(set.is_match(r), picked, "{} for {}", &pattern, r);
            }
            // the whole save folder can't be picked
            prop_assert_eq!(pattern_for(&files, root, true), None);
        }
    }
}

#[cfg(unix)]
#[test]
fn settings_that_cannot_be_read_are_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let (_root, pc, _) = two_pcs();
    let before = update_settings(&pc.ctx, |s| s.limit = 77).unwrap();
    let path = pc.ctx.user_data.join("local-saves.json");
    let allow = |mode| {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    allow(0o000);
    settings(&pc.ctx);
    let changed = update_settings(&pc.ctx, |s| s.asked = true);
    allow(0o600);
    assert!(changed.is_err());
    assert_eq!(settings(&pc.ctx), before);
}

#[cfg(unix)]
proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(16))]
    #[test]
    fn a_change_to_the_settings_is_kept_or_refused_but_never_loses_others(
        changes in proptest::collection::vec((proptest::bool::ANY, 1usize..500), 1..12),
    ) {
        use std::os::unix::fs::PermissionsExt;
        let (_root, pc, _) = two_pcs();
        let mut expected = settings(&pc.ctx);
        let path = pc.ctx.user_data.join("local-saves.json");
        for (readable, limit) in changes {
            let allow = |mode| {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            };
            allow(if readable { 0o600 } else { 0o000 });
            settings(&pc.ctx);
            let changed = update_settings(&pc.ctx, |s| s.limit = limit as _);
            allow(0o600);
            proptest::prop_assert_eq!(changed.is_ok(), readable);
            if readable {
                expected.limit = limit as _;
            }
            proptest::prop_assert_eq!(&settings(&pc.ctx), &expected);
        }
    }
}

use super::install::{Marker, read_marker};
use super::releases::{Release, Tool, tool_of_folder};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    pub name: String,
    pub path: PathBuf,
    pub tool: Option<Tool>,
    pub marker: Option<Marker>,
    pub removable: bool,
    pub used_by_steam: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub key: String,
    pub title: String,
    pub prefix: PathBuf,
    pub proton: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix {
    pub path: PathBuf,
    pub games: Vec<Game>,
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(|line| line.split("//").next().unwrap_or_default())
        .flat_map(|line| {
            line.split('"').enumerate().flat_map(|(index, part)| {
                if index % 2 == 1 {
                    vec![part]
                } else {
                    part.split_whitespace().collect()
                }
            })
        })
}

fn mapped_by_steam(home: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for root in crate::umu::steam_roots(home) {
        let Ok(text) = std::fs::read_to_string(root.join("config/config.vdf")) else {
            continue;
        };
        let mut words = words(&text).skip_while(|word| *word != "CompatToolMapping");
        let mut depth = 0;
        while let Some(word) = words.next() {
            match word {
                "{" => depth += 1,
                "}" if depth <= 1 => break,
                "}" => depth -= 1,
                "name" if depth > 0 => names.extend(words.next().map(str::to_string)),
                _ => {}
            }
        }
    }
    names
}

fn internal_name(tool: &Path) -> Option<String> {
    let text = std::fs::read_to_string(tool.join("compatibilitytool.vdf")).ok()?;
    let mut words = words(&text).skip_while(|word| *word != "compat_tools");
    words.nth(2).map(str::to_string)
}

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn tool_dirs(home: &Path, own_tools: Option<&Path>) -> Vec<PathBuf> {
    crate::umu::steam_roots(home)
        .into_iter()
        .map(|root| root.join("compatibilitytools.d"))
        .chain(own_tools.map(Path::to_path_buf))
        .filter_map(|dir| dir.canonicalize().ok())
        .collect()
}

fn is_own_tool(path: &Path, tool_dirs: &[PathBuf]) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
        && path
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .is_some_and(|parent| tool_dirs.contains(&parent))
}

pub fn installed(home: &Path, own_tools: Option<&Path>) -> Vec<Installed> {
    let dirs = tool_dirs(home, own_tools);
    let mut paths: Vec<PathBuf> =
        crate::umu::proton_versions(home, own_tools.map(Path::to_path_buf))
            .into_iter()
            .map(|version| version.path)
            .collect();
    for entry in dirs.iter().filter_map(|dir| std::fs::read_dir(dir).ok()) {
        for path in entry.flatten().map(|entry| entry.path()) {
            let is_tool = path.join("compatibilitytool.vdf").is_file()
                || path.join(super::install::MARKER).is_file();
            if is_tool {
                paths.push(real(&path));
            }
        }
    }
    paths.sort();
    paths.dedup();
    let mapped = mapped_by_steam(home);
    let mut found: Vec<Installed> = paths
        .into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let marker = read_marker(&path);
            let tool = marker
                .as_ref()
                .and_then(|marker| Tool::ALL.into_iter().find(|tool| tool.id() == marker.tool))
                .or_else(|| tool_of_folder(&name));
            let removable = is_own_tool(&path, &dirs);
            let used_by_steam = mapped.contains(&name)
                || internal_name(&path).is_some_and(|it| mapped.contains(&it));
            Installed {
                name,
                path,
                tool,
                marker,
                removable,
                used_by_steam,
            }
        })
        .collect();
    found.sort_by(|a, b| hydra_core::library::locale_compare(&a.name, &b.name));
    found
}

pub fn is_unused(version: &Installed, games: &[Game], default: Option<&Path>) -> bool {
    version.removable
        && !version.used_by_steam
        && users_of(&version.path, games).is_empty()
        && default.is_none_or(|default| real(default) != version.path)
}

pub fn install_dir(home: &Path, own_tools: &Path) -> PathBuf {
    crate::umu::steam_roots(home)
        .into_iter()
        .find(|root| root.join("steamapps").is_dir())
        .map(|root| root.join("compatibilitytools.d"))
        .unwrap_or_else(|| own_tools.to_path_buf())
}

pub fn check_tool(version: &Path, home: &Path, own_tools: Option<&Path>) -> Result<(), String> {
    if !is_own_tool(version, &tool_dirs(home, own_tools)) {
        return Err(format!(
            "{} is not a tool Hydra+ can remove",
            version.display()
        ));
    }
    Ok(())
}

pub fn remove_version(version: &Path, home: &Path, own_tools: Option<&Path>) -> Result<(), String> {
    check_tool(version, home, own_tools)?;
    std::fs::remove_dir_all(version).map_err(|error| format!("removing the version: {error}"))
}

pub fn update_for(version: &Installed, all: &[Installed], releases: &[Release]) -> Option<Release> {
    let tool = version.tool?;
    let same_tool = || releases.iter().filter(move |release| release.tool == tool);
    let nightly = match &version.marker {
        Some(marker) => marker.nightly,
        None => same_tool()
            .find(|release| release.is_installed_as(&version.name))
            .is_some_and(|release| release.nightly),
    };
    let newest = same_tool().find(|release| release.nightly == nightly)?;
    installed_release(newest, all)
        .is_none()
        .then(|| newest.clone())
}

pub fn installed_release<'a>(release: &Release, all: &'a [Installed]) -> Option<&'a Installed> {
    all.iter().find(|version| match &version.marker {
        Some(marker) => {
            version.tool == Some(release.tool)
                && marker.tag == release.tag
                && marker.stem == release.stem
        }
        None => release.is_installed_as(&version.name),
    })
}

pub fn folder_size(path: &Path) -> u64 {
    let Ok(meta) = path.symlink_metadata() else {
        return 0;
    };
    if !meta.is_dir() {
        return meta.len();
    }
    std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| folder_size(&entry.path()))
                .sum()
        })
        .unwrap_or_default()
}

pub fn game_of(
    key: &str,
    record: &Map<String, Value>,
    prefs: Option<&Map<String, Value>>,
) -> Option<Game> {
    if record.get("isDeleted").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let text = |field: &str| record.get(field).and_then(Value::as_str);
    let context = crate::compatibility_context(Some(record), prefs, text("objectId")?);
    let prefix = context.wine_prefix?;
    Some(Game {
        key: key.to_string(),
        title: text("title").unwrap_or(key).to_string(),
        prefix,
        proton: context.proton_path,
    })
}

pub fn group(mut games: Vec<Game>) -> Vec<Prefix> {
    games.sort_by(|a, b| hydra_core::library::locale_compare(&a.title, &b.title));
    let mut found: Vec<Prefix> = Vec::new();
    games.retain(|game| !super::prefix::in_steam(&game.prefix));
    for game in games {
        match found.iter_mut().find(|prefix| prefix.path == game.prefix) {
            Some(prefix) => prefix.games.push(game),
            None => found.push(Prefix {
                path: game.prefix.clone(),
                games: vec![game],
            }),
        }
    }
    found
}

pub fn users_of<'a>(version: &Path, games: &'a [Game]) -> Vec<&'a Game> {
    let version = real(version);
    games
        .iter()
        .filter(|game| {
            game.proton
                .as_deref()
                .is_some_and(|used| real(used) == version)
        })
        .collect()
}

pub fn fallback<'a>(removed: &Path, default: Option<&'a Path>) -> Option<&'a Path> {
    default.filter(|default| {
        crate::umu::is_valid_proton_path(default) && real(default) != real(removed)
    })
}

pub fn repoint(map: &mut Map<String, Value>, field: &str, old: &Path, new: Option<&Path>) -> bool {
    let used = map.get(field).and_then(Value::as_str);
    if !used.is_some_and(|used| real(Path::new(used)) == real(old)) {
        return false;
    }
    let new = new.map_or(Value::Null, |new| new.to_string_lossy().into_owned().into());
    map.insert(field.into(), new);
    true
}

pub fn fresh_registry(proton: Option<&Path>) -> Option<PathBuf> {
    Some(proton?.join("files/share/default_pfx/user.reg")).filter(|path| path.is_file())
}

pub fn backup_dir(save_game_dir: Option<&Path>, user_data: &Path, key: &str) -> PathBuf {
    if let Some(dir) = save_game_dir {
        return dir.join("prefix-backups");
    }
    let name: String = key
        .chars()
        .map(|c| match c {
            ':' => '-',
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => c,
            _ => '_',
        })
        .collect();
    user_data.join("prefix-backups").join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "hydra-wine-library-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn folder(&self, at: &str, files: &[&str]) -> PathBuf {
            let dir = self.0.join(at);
            std::fs::create_dir_all(&dir).unwrap();
            for file in files {
                std::fs::write(dir.join(file), "12345").unwrap();
            }
            dir
        }

        fn proton(&self, at: &str) -> PathBuf {
            self.folder(at, &["proton", "toolmanifest.vdf"])
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const STEAM_TOOLS: &str = "home/.local/share/Steam/compatibilitytools.d";

    fn version(name: &str, nightly: Option<bool>) -> Installed {
        Installed {
            name: name.into(),
            path: PathBuf::from("/tools").join(name),
            tool: tool_of_folder(name),
            marker: nightly.map(|nightly| Marker {
                tool: "proton-cachyos".into(),
                tag: name.into(),
                stem: name.into(),
                date: "2026-12-01".into(),
                nightly,
            }),
            removable: true,
            used_by_steam: false,
        }
    }

    fn release(tag: &str, nightly: bool) -> Release {
        Release {
            tool: Tool::Cachyos,
            tag: tag.into(),
            stem: format!("proton-{tag}-x86_64"),
            date: "2026-12-26".into(),
            size: None,
            url: String::new(),
            checksum: None,
            nightly,
        }
    }

    fn game(title: &str, prefix: &str, proton: Option<&Path>) -> Game {
        Game {
            key: format!("steam:{title}"),
            title: title.into(),
            prefix: prefix.into(),
            proton: proton.map(Path::to_path_buf),
        }
    }

    #[test]
    fn lists_steam_proton_as_fixed_and_tools_as_removable() {
        let scratch = Scratch::new();
        let home = scratch.0.join("home");
        let steam = scratch.proton("home/.local/share/Steam/steamapps/common/Proton 10.0");
        let ge = scratch.proton(&format!("{STEAM_TOOLS}/GE-Proton10-1"));
        let boxtron = scratch.folder(
            &format!("{STEAM_TOOLS}/boxtron"),
            &["compatibilitytool.vdf"],
        );
        scratch.folder(&format!("{STEAM_TOOLS}/not-a-tool"), &["readme"]);
        let own = scratch.0.join("own");
        let tkg = scratch.proton("own/proton-tkg-5");

        let found: Vec<_> = installed(&home, Some(&own))
            .into_iter()
            .filter(|found| found.path.starts_with(&scratch.0))
            .map(|found| (found.path, found.tool, found.removable))
            .collect();

        assert_eq!(
            found,
            [
                (boxtron, Some(Tool::Boxtron), true),
                (ge, Some(Tool::GeProton), true),
                (steam, None, false),
                (tkg, Some(Tool::Tkg), true),
            ]
        );
    }

    #[test]
    fn keeps_tools_that_steam_or_the_default_still_use() {
        let scratch = Scratch::new();
        let home = scratch.0.join("home");
        let used = scratch.proton(&format!("{STEAM_TOOLS}/GE-Proton10-1"));
        let renamed = scratch.proton(&format!("{STEAM_TOOLS}/folder"));
        let free = scratch.proton(&format!("{STEAM_TOOLS}/GE-Proton9-1"));
        std::fs::write(
            renamed.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n \"compat_tools\"\n {\n  \"Inner\" // name\n  {\n",
        )
        .unwrap();
        let config = scratch.folder("home/.local/share/Steam/config", &[]);
        std::fs::write(
            config.join("config.vdf"),
            r#""x" { "CompatToolMapping" { "0" { "name" "GE-Proton10-1" "priority" "75" }
                "7" { "name" "Inner" } } "Other" { "name" "GE-Proton9-1" } }"#,
        )
        .unwrap();

        let found = installed(&home, None);
        let steam = |path: &Path| {
            let version = found.iter().find(|version| version.path == path).unwrap();
            version.used_by_steam
        };
        assert!(steam(&used) && steam(&renamed) && !steam(&free));

        let free_one = found.iter().find(|version| version.path == free).unwrap();
        assert!(is_unused(free_one, &[], None));
        assert!(!is_unused(free_one, &[], Some(&free)));
        assert!(!is_unused(
            free_one,
            &[game("One", "/1", Some(&free))],
            None
        ));
        let used_one = found.iter().find(|version| version.path == used).unwrap();
        assert!(!is_unused(used_one, &[], None));
    }

    #[test]
    fn installs_into_steam_when_there_is_one() {
        let scratch = Scratch::new();
        let home = scratch.folder("home", &[]);
        let own = scratch.0.join("own");

        assert_eq!(install_dir(&home, &own), own);

        scratch.folder("home/.local/share/Steam/steamapps", &[]);
        assert_eq!(install_dir(&home, &own), scratch.0.join(STEAM_TOOLS));
    }

    #[test]
    fn removes_only_tool_folders() {
        let scratch = Scratch::new();
        let home = scratch.0.join("home");
        let ge = scratch.proton(&format!("{STEAM_TOOLS}/GE-Proton10-1"));
        let steam = scratch.proton("home/.local/share/Steam/steamapps/common/Proton 10.0");
        let outside = scratch.proton("elsewhere/GE-Proton9-1");
        let link = scratch.0.join(STEAM_TOOLS).join("linked");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        for refused in [&steam, &outside, &link, &scratch.0.join(STEAM_TOOLS)] {
            assert!(remove_version(refused, &home, None).is_err(), "{refused:?}");
        }
        assert_eq!(remove_version(&ge, &home, None), Ok(()));

        assert!(!ge.exists());
        assert!(steam.exists() && outside.exists() && link.exists());
    }

    #[test]
    fn offers_the_newest_release_of_the_same_channel() {
        let releases = [
            release("cachyos-3-nightly", true),
            release("cachyos-2", false),
            release("cachyos-1", false),
        ];
        let old = version("proton-cachyos-1", None);
        let night = version("proton-cachyos-0-nightly", Some(true));
        let all = [old.clone(), night.clone()];

        let tag = |found: Option<Release>| found.map(|release| release.tag);
        assert_eq!(
            tag(update_for(&old, &all, &releases)),
            Some("cachyos-2".into())
        );
        assert_eq!(
            tag(update_for(&night, &all, &releases)),
            Some("cachyos-3-nightly".into())
        );

        let new = version("proton-cachyos-2-x86_64", None);
        let all = [old.clone(), new.clone()];
        assert_eq!(update_for(&old, &all, &releases), None);
        assert_eq!(update_for(&new, &all, &releases), None);
        assert_eq!(
            update_for(&version("Proton 10.0", None), &all, &releases),
            None
        );
    }

    #[test]
    fn knows_a_release_installed_under_another_folder_name() {
        let mut boxtron = version("boxtron", Some(false));
        boxtron.tool = Some(Tool::Boxtron);
        boxtron.marker.as_mut().unwrap().tag = "v0.5.4".into();
        boxtron.marker.as_mut().unwrap().stem = "boxtron".into();
        let newer = Release {
            tool: Tool::Boxtron,
            stem: "boxtron".into(),
            ..release("v0.5.5", false)
        };
        let same = Release {
            tool: Tool::Boxtron,
            stem: "boxtron".into(),
            ..release("v0.5.4", false)
        };
        let all = [boxtron.clone()];

        assert_eq!(installed_release(&same, &all), Some(&all[0]));
        assert_eq!(installed_release(&newer, &all), None);
        assert_eq!(update_for(&all[0], &all, std::slice::from_ref(&same)), None);
        assert_eq!(
            update_for(&all[0], &all, std::slice::from_ref(&newer)),
            Some(newer.clone())
        );
    }

    #[test]
    fn folder_size_does_not_follow_links() {
        let scratch = Scratch::new();
        let dir = scratch.folder("a/b", &["one", "two"]);
        std::os::unix::fs::symlink(&dir, scratch.0.join("a/again")).unwrap();
        let link = std::fs::symlink_metadata(scratch.0.join("a/again"))
            .unwrap()
            .len();

        assert_eq!(folder_size(&scratch.0.join("a")), 10 + link);
        assert_eq!(folder_size(&scratch.0.join("missing")), 0);
    }

    #[test]
    fn reads_a_game_and_leaves_steam_and_deleted_ones_out() {
        let scratch = Scratch::new();
        let proton = scratch.proton("proton");
        let prefs = json!({ "defaultProtonPath": proton });
        let read =
            |record: Value| game_of("steam:10", record.as_object().unwrap(), prefs.as_object());

        let prefix = scratch.0.join("prefix");
        assert_eq!(
            read(json!({ "title": "Ten", "objectId": "10", "winePrefixPath": prefix })),
            Some(Game {
                key: "steam:10".into(),
                title: "Ten".into(),
                prefix,
                proton: Some(proton.clone()),
            })
        );
        let in_steam =
            read(json!({ "objectId": "10", "winePrefixPath": "/s/steamapps/compatdata/10" }))
                .unwrap();
        assert_eq!(in_steam.proton, Some(proton.clone()));
        assert_eq!(group(vec![in_steam]), []);
        assert_eq!(
            read(json!({ "objectId": "10", "winePrefixPath": "/p", "isDeleted": true })),
            None
        );
    }

    #[test]
    fn a_shared_prefix_names_all_its_games() {
        let found = group(vec![
            game("Zed", "/shared", None),
            game("Mid", "/own", None),
            game("Ace", "/shared", None),
        ]);

        let shown: Vec<_> = found
            .iter()
            .map(|prefix| {
                let titles: Vec<_> = prefix
                    .games
                    .iter()
                    .map(|game| game.title.as_str())
                    .collect();
                (prefix.path.to_str().unwrap(), titles)
            })
            .collect();
        assert_eq!(
            shown,
            [("/shared", vec!["Ace", "Zed"]), ("/own", vec!["Mid"])]
        );
    }

    #[test]
    fn finds_the_games_using_a_version() {
        let scratch = Scratch::new();
        let proton = scratch.proton("proton");
        let alias = scratch.0.join("alias");
        std::os::unix::fs::symlink(&proton, &alias).unwrap();
        let games = [
            game("One", "/1", Some(&alias)),
            game("Two", "/2", None),
            game("Three", "/3", Some(&proton)),
        ];

        let found: Vec<_> = users_of(&proton, &games)
            .iter()
            .map(|game| game.title.as_str())
            .collect();
        assert_eq!(found, ["One", "Three"]);
    }

    #[test]
    fn moves_only_the_records_that_used_the_old_version() {
        let mut record = json!({ "protonPath": "/tools/old", "other": "/tools/old" });
        let record = record.as_object_mut().unwrap();
        let (old, new) = (Path::new("/tools/old"), Path::new("/tools/new"));

        assert!(repoint(record, "protonPath", old, Some(new)));
        assert!(!repoint(record, "protonPath", old, Some(new)));
        assert!(!repoint(record, "defaultProtonPath", old, Some(new)));

        assert_eq!(record["protonPath"], "/tools/new");
        assert_eq!(record["other"], "/tools/old");
        assert_eq!(record.len(), 2);
    }

    #[test]
    fn a_removed_version_leaves_its_games_on_the_default() {
        let scratch = Scratch::new();
        let (gone, default) = (scratch.proton("gone"), scratch.proton("default"));
        let alias = scratch.0.join("alias");
        std::os::unix::fs::symlink(&gone, &alias).unwrap();
        let prefs = json!({ "defaultProtonPath": default });
        for picked in [&gone, &alias] {
            let mut record =
                json!({ "objectId": "10", "protonPath": picked, "winePrefixPath": "/p" });
            let record = record.as_object_mut().unwrap();

            assert!(repoint(record, "protonPath", &gone, None));
            assert!(record["protonPath"].is_null());
            assert_eq!(
                game_of("steam:10", record, prefs.as_object())
                    .unwrap()
                    .proton,
                Some(default.clone())
            );
        }
    }

    #[test]
    fn falls_back_to_the_default_unless_it_is_the_one_removed() {
        let scratch = Scratch::new();
        let (gone, default) = (scratch.proton("gone"), scratch.proton("default"));
        let broken = scratch.0.join("broken");

        assert_eq!(fallback(&gone, Some(&default)), Some(default.as_path()));
        assert_eq!(fallback(&gone, Some(&gone)), None);
        assert_eq!(fallback(&gone, Some(&broken)), None);
        assert_eq!(fallback(&gone, None), None);
    }

    #[test]
    fn takes_the_fresh_registry_from_the_proton() {
        let scratch = Scratch::new();
        let proton = scratch.proton("proton");

        assert_eq!(fresh_registry(Some(&proton)), None);
        assert_eq!(fresh_registry(None), None);

        let pfx = scratch.folder("proton/files/share/default_pfx", &["user.reg"]);
        assert_eq!(fresh_registry(Some(&proton)), Some(pfx.join("user.reg")));
    }

    #[test]
    fn keeps_backups_with_the_saves_else_in_the_app_folder() {
        let data = Path::new("/data");

        assert_eq!(
            backup_dir(Some(Path::new("/saves/steam-10")), data, "steam:10"),
            Path::new("/saves/steam-10/prefix-backups")
        );
        assert_eq!(
            backup_dir(None, data, "custom:../a/b"),
            Path::new("/data/prefix-backups/custom-___a_b")
        );
    }

    proptest! {
        #[test]
        fn removing_a_version_clears_it_and_touches_nothing_else(
            picked in proptest::collection::vec("/tools/[ab]", 0..6),
        ) {
            for before in picked {
                let mut record = Map::from_iter([("protonPath".to_string(), json!(before))]);
                let moved = repoint(&mut record, "protonPath", Path::new("/tools/a"), None);
                prop_assert_eq!(moved, before == "/tools/a");
                let after = if moved { Value::Null } else { json!(before) };
                prop_assert_eq!(&record["protonPath"], &after);
            }
        }
    }
}

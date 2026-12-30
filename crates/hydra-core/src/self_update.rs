use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub mod fetch;
pub mod handover;
pub mod parts;
pub mod updater;
pub mod zsync;

const DAY_SECONDS: u64 = 86_400;
const PACKAGE_DIR: &str = "/opt/hydraplus";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    AppImage,
    Flatpak,
    Arch,
    Deb,
    Source,
}

pub fn install_kind(
    appimage: Option<&Path>,
    flatpak: bool,
    exe: &Path,
    pacman: bool,
) -> InstallKind {
    if appimage.is_some() {
        InstallKind::AppImage
    } else if flatpak {
        InstallKind::Flatpak
    } else if !exe.starts_with(PACKAGE_DIR) {
        InstallKind::Source
    } else if pacman {
        InstallKind::Arch
    } else {
        InstallKind::Deb
    }
}

pub fn running_appimage(
    appimage: Option<OsString>,
    appdir: Option<OsString>,
    exe: &Path,
) -> Option<PathBuf> {
    let appdir = appdir.filter(|value| !value.is_empty())?;
    let appimage = appimage.filter(|value| !value.is_empty())?;
    exe.starts_with(appdir).then(|| appimage.into())
}

pub fn root_folder(data_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let set = |value: Option<OsString>| value.filter(|value| !value.is_empty()).map(PathBuf::from);
    set(data_home)
        .or_else(|| set(home).map(|home| home.join(".local/share")))
        .map(|data| data.join("hydraplus/app"))
}

pub fn root() -> Option<PathBuf> {
    root_folder(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
}

pub fn launch_program(packaged: Option<OsString>, current: Option<PathBuf>) -> Option<PathBuf> {
    packaged
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or(current)
}

pub fn program() -> Option<PathBuf> {
    launch_program(
        std::env::var_os(handover::PACKAGED_ENV),
        std::env::current_exe().ok(),
    )
}

pub fn appimage() -> Option<PathBuf> {
    running_appimage(
        std::env::var_os("APPIMAGE"),
        std::env::var_os("APPDIR"),
        &std::env::current_exe().ok()?,
    )
}

pub fn current_install() -> InstallKind {
    let exe = std::env::current_exe().unwrap_or_default();
    install_kind(
        appimage().as_deref(),
        Path::new("/.flatpak-info").exists(),
        &program().unwrap_or(exe),
        Path::new("/usr/bin/pacman").exists(),
    )
}

pub fn installed_label() -> BuildLabel {
    BuildLabel::parse(env!("HYDRAPLUS_BUILD_LABEL")).unwrap_or(BuildLabel {
        version: (0, 0, 0),
        stage: Stage::Beta,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Beta,
    Candidate(u64, u64),
    Release(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BuildLabel {
    version: (u64, u64, u64),
    stage: Stage,
}

impl BuildLabel {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_prefix("hydraplus-").unwrap_or(text);
        let text = text.strip_prefix('v').unwrap_or(text);
        let (version, suffix) = match text.split_once('-') {
            Some((version, suffix)) => (version, Some(suffix)),
            None => (text, None),
        };
        let mut parts = version.splitn(4, '.');
        let mut part = || parts.next().and_then(number);
        let version = (part()?, part()?, part()?);
        let stage = match (parts.next(), suffix) {
            (None, None) => Stage::Release(0),
            (None, Some(suffix)) if suffix.starts_with("beta-") => Stage::Beta,
            (None, Some(suffix)) => Stage::Release(number(suffix)?),
            (Some(candidate), Some(build)) => {
                Stage::Candidate(number(candidate.strip_prefix("rc")?)?, number(build)?)
            }
            (Some(_), None) => return None,
        };
        Some(Self { version, stage })
    }
}

fn number(text: &str) -> Option<u64> {
    text.parse().ok()
}

impl fmt::Display for BuildLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (major, minor, patch) = self.version;
        write!(f, "v{major}.{minor}.{patch}")?;
        match self.stage {
            Stage::Beta => write!(f, "-beta"),
            Stage::Candidate(candidate, build) => write!(f, ".rc{candidate}-{build}"),
            Stage::Release(0) => Ok(()),
            Stage::Release(revision) => write!(f, "-{revision}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub label: BuildLabel,
    pub date: String,
    pub notes: String,
    pub assets: Vec<Asset>,
}

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn parse_release(value: &Value) -> Option<Release> {
    if flag(value, "draft") || flag(value, "prerelease") {
        return None;
    }
    let assets = value
        .get("assets")
        .and_then(Value::as_array)
        .map(|assets| {
            assets
                .iter()
                .map(|asset| Asset {
                    name: string(asset, "name"),
                    size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
                    url: string(asset, "browser_download_url"),
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Release {
        label: BuildLabel::parse(&string(value, "tag_name"))?,
        date: string(value, "published_at"),
        notes: string(value, "body"),
        assets,
    })
}

pub fn parse_releases(payload: &Value) -> Vec<Release> {
    let mut releases: Vec<Release> = payload
        .as_array()
        .map(|list| list.iter().filter_map(parse_release).collect())
        .unwrap_or_default();
    releases.sort_by_key(|release| std::cmp::Reverse(release.label));
    releases
}

pub fn with_history(mut updates: Vec<Release>, history: Vec<Release>) -> Vec<Release> {
    for release in history {
        if updates.iter().all(|known| known.label != release.label) {
            updates.push(release);
        }
    }
    updates.sort_by_key(|release| std::cmp::Reverse(release.label));
    updates
}

pub fn newer_release(releases: &[Release], installed: BuildLabel) -> Option<&Release> {
    releases
        .iter()
        .filter(|release| release.label > installed)
        .max_by_key(|release| release.label)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub lines: Vec<String>,
}

pub fn whats_new(notes: &str) -> Vec<Section> {
    let mut sections = Vec::new();
    let mut current = Section {
        title: String::new(),
        lines: Vec::new(),
    };
    let headed = notes.lines().any(|line| line.starts_with("## "));
    for line in notes.lines().map(str::trim) {
        if let Some(title) = line.strip_prefix("## ") {
            let title = title.trim().to_string();
            let previous = std::mem::replace(
                &mut current,
                Section {
                    title,
                    lines: Vec::new(),
                },
            );
            sections.push(previous);
        } else if !line.is_empty() {
            let text = line.strip_prefix("- ").unwrap_or(line);
            current.lines.push(text.replace("**", "").replace('`', ""));
        }
    }
    sections.push(current);
    sections.retain(|section| {
        !section.lines.is_empty()
            && !section.title.eq_ignore_ascii_case("install")
            && !(headed && section.title.is_empty())
    });
    sections
}

pub fn should_notify(last: Option<u64>, now: u64) -> bool {
    last.is_none_or(|last| now < last || now - last >= DAY_SECONDS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn label(text: &str) -> BuildLabel {
        BuildLabel::parse(text).unwrap_or_else(|| panic!("no label in {text}"))
    }

    #[test]
    fn labels_order_as_releases_are_published() {
        let order = [
            "v1.0.1",
            "v1.0.2.rc1-1",
            "v1.0.2.rc1-2",
            "v1.0.2.rc1-10",
            "v1.0.2.rc2-1",
            "v1.0.2",
            "v1.0.2-1",
            "v1.0.2-2",
            "v1.0.10",
        ];
        for pair in order.windows(2) {
            assert!(label(pair[0]) < label(pair[1]), "{pair:?}");
        }
    }

    #[test]
    fn tags_and_bare_versions_read_the_same() {
        assert_eq!(label("hydraplus-v1.0.2-2"), label("v1.0.2-2"));
        assert_eq!(label("1.0.2"), label("v1.0.2"));
    }

    #[test]
    fn a_beta_build_is_older_than_its_release_and_newer_than_the_last() {
        let beta = label("1.0.2-beta-65a55e9");
        assert!(beta < label("v1.0.2"));
        assert!(beta > label("v1.0.1-3"));
    }

    #[test]
    fn other_text_is_not_a_label() {
        for text in [
            "",
            "v",
            "nightly",
            "v1.0",
            "v1.0.2.rc1",
            "v1.0.2-x",
            "v1.0.2-",
        ] {
            assert_eq!(BuildLabel::parse(text), None, "{text}");
        }
    }

    #[test]
    fn shows_as_the_release_title_does() {
        for text in ["v1.0.1", "v1.0.2-2", "v1.0.2.rc1-1"] {
            assert_eq!(label(text).to_string(), text);
        }
    }

    fn release(tag: &str, prerelease: bool, draft: bool) -> serde_json::Value {
        json!({
            "tag_name": tag,
            "prerelease": prerelease,
            "draft": draft,
            "body": format!("notes of {tag}"),
            "published_at": "2026-12-29T10:00:00Z",
            "assets": [{
                "name": "SHA256SUMS",
                "size": 12,
                "browser_download_url": format!("https://example.invalid/{tag}/SHA256SUMS"),
            }],
        })
    }

    #[test]
    fn only_published_stable_releases_are_read_newest_first() {
        let list = json!([
            release("hydraplus-v1.0.1", false, false),
            release("hydraplus-v1.0.3", false, true),
            release("hydraplus-v1.0.2.rc1-1", true, false),
            release("hydraplus-v1.0.2", false, false),
            release("something-else", false, false),
        ]);
        let releases = parse_releases(&list);
        let labels: Vec<String> = releases.iter().map(|r| r.label.to_string()).collect();
        assert_eq!(labels, ["v1.0.2", "v1.0.1"]);
        assert_eq!(releases[0].notes, "notes of hydraplus-v1.0.2");
        assert_eq!(releases[0].date, "2026-12-29T10:00:00Z");
        assert_eq!(releases[0].assets[0].name, "SHA256SUMS");
        assert_eq!(releases[0].assets[0].size, 12);
    }

    #[test]
    fn whats_new_lists_patches_and_old_releases_once() {
        let list = |tags: &[&str], notes: &str| {
            let list: Vec<_> = tags
                .iter()
                .map(|tag| {
                    let mut release = release(tag, false, false);
                    release["body"] = json!(notes);
                    release
                })
                .collect();
            parse_releases(&json!(list))
        };
        let updates = list(&["hydraplus-v1.0.2", "hydraplus-v1.0.2-2"], "updates");
        let history = list(
            &["hydraplus-v1.0.0", "hydraplus-v1.0.2", "hydraplus-v1.0.1"],
            "history",
        );
        let merged = with_history(updates, history);
        let shown: Vec<_> = merged
            .iter()
            .map(|release| (release.label.to_string(), release.notes.as_str()))
            .collect();
        let expected = [
            ("v1.0.2-2", "updates"),
            ("v1.0.2", "updates"),
            ("v1.0.1", "history"),
            ("v1.0.0", "history"),
        ];
        assert_eq!(shown, expected.map(|(label, notes)| (label.into(), notes)));
    }

    #[test]
    fn a_newer_release_is_the_update() {
        let releases = parse_releases(&json!([
            release("hydraplus-v1.0.1", false, false),
            release("hydraplus-v1.0.2", false, false),
        ]));
        let found = newer_release(&releases, label("v1.0.1")).map(|r| r.label);
        assert_eq!(found, Some(label("v1.0.2")));
        assert_eq!(newer_release(&releases, label("v1.0.2")), None);
        assert_eq!(newer_release(&releases, label("v1.0.3.rc1-1")), None);
    }

    #[test]
    fn the_notification_shows_at_most_once_a_day() {
        assert!(should_notify(None, 1_000));
        assert!(!should_notify(Some(1_000), 1_000 + 86_399));
        assert!(should_notify(Some(1_000), 1_000 + 86_400));
        assert!(should_notify(Some(500_000), 1_000));
    }

    #[test]
    fn this_build_knows_its_label() {
        let version = include_str!("../../../HYDRAPLUS_VERSION").trim();
        let installed = installed_label();
        assert!(
            installed >= label(&format!("{version}-beta-local")),
            "{installed}"
        );
    }

    fn found(appimage: Option<&str>, flatpak: bool, exe: &str, pacman: bool) -> InstallKind {
        install_kind(appimage.map(Path::new), flatpak, Path::new(exe), pacman)
    }

    #[test]
    fn the_install_kind_follows_where_the_app_runs_from() {
        let packaged = "/opt/hydraplus/hydraplus";
        assert_eq!(
            found(
                Some("/home/a/Hydra.AppImage"),
                false,
                "/tmp/.mount_x/usr/bin/hydraplus",
                false
            ),
            InstallKind::AppImage
        );
        assert_eq!(
            found(None, true, "/app/hydraplus/hydraplus", false),
            InstallKind::Flatpak
        );
        assert_eq!(found(None, false, packaged, true), InstallKind::Arch);
        assert_eq!(found(None, false, packaged, false), InstallKind::Deb);
        assert_eq!(
            found(None, false, "/home/a/Hydra+/target/debug/hydra", true),
            InstallKind::Source
        );
    }

    #[test]
    fn another_apps_appimage_is_not_ours() {
        let ours = |appimage: &str, appdir: &str, exe: &str| {
            running_appimage(Some(appimage.into()), Some(appdir.into()), Path::new(exe))
        };
        assert_eq!(
            ours(
                "/h/Hydra.AppImage",
                "/tmp/.mount_h",
                "/tmp/.mount_h/usr/bin/hydraplus"
            ),
            Some(PathBuf::from("/h/Hydra.AppImage"))
        );
        assert_eq!(
            ours(
                "/h/Term.AppImage",
                "/tmp/.mount_t",
                "/opt/hydraplus/hydraplus"
            ),
            None
        );
        assert_eq!(running_appimage(None, None, Path::new("/x")), None);
    }

    #[test]
    fn updates_live_in_the_users_data_folder() {
        assert_eq!(
            root_folder(Some("/d".into()), Some("/h".into())),
            Some(PathBuf::from("/d/hydraplus/app"))
        );
        assert_eq!(
            root_folder(Some("".into()), Some("/h".into())),
            Some(PathBuf::from("/h/.local/share/hydraplus/app"))
        );
        assert_eq!(root_folder(None, None), None);
    }

    #[test]
    fn shortcuts_start_the_packaged_app_not_the_updated_copy() {
        let current = PathBuf::from("/h/app/v1.0.3/hydraplus");
        assert_eq!(
            launch_program(
                Some("/opt/hydraplus/hydraplus".into()),
                Some(current.clone())
            ),
            Some(PathBuf::from("/opt/hydraplus/hydraplus"))
        );
        assert_eq!(
            launch_program(Some("".into()), Some(current.clone())),
            Some(current)
        );
    }

    #[test]
    fn whats_new_keeps_the_sections_and_leaves_out_the_install_steps() {
        let notes = "Changes since v1.0.0.\r\n\r\n## Steam Import\r\n\r\n- Add **Steam** games.\r\n- No `account` needed.\r\n\r\n## Install\r\n\r\n| System | File |\r\n|---|---|\r\n| Arch | pkg |\r\n\r\nThere is no updater.\r\n";
        assert_eq!(
            whats_new(notes),
            [Section {
                title: "Steam Import".into(),
                lines: vec!["Add Steam games.".into(), "No account needed.".into()],
            }]
        );
    }

    #[test]
    fn notes_without_headings_are_one_untitled_section() {
        assert_eq!(
            whats_new("- One fix\nPlain line"),
            [Section {
                title: String::new(),
                lines: vec!["One fix".into(), "Plain line".into()],
            }]
        );
        assert_eq!(whats_new(""), []);
    }

    proptest! {
        #[test]
        fn a_label_reads_back_as_written(
            version in (0u64..1000, 0u64..1000, 0u64..1000),
            candidate in proptest::option::of((0u64..100, 0u64..100)),
            revision in 0u64..100,
        ) {
            let written = match candidate {
                Some((rc, build)) => format!("v{}.{}.{}.rc{rc}-{build}", version.0, version.1, version.2),
                None if revision > 0 => format!("v{}.{}.{}-{revision}", version.0, version.1, version.2),
                None => format!("v{}.{}.{}", version.0, version.1, version.2),
            };
            let read = label(&written);
            prop_assert_eq!(read.to_string(), written);
        }
    }
}

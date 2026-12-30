use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    GeProton,
    Cachyos,
    Tkg,
    Wineland,
    Boxtron,
    Luxtorpeda,
    Roberta,
    SteamTinkerLaunch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checksum {
    Sha256(String),
    Sha512Url(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub tool: Tool,
    pub tag: String,
    pub stem: String,
    pub date: String,
    pub size: Option<u64>,
    pub url: String,
    pub checksum: Option<Checksum>,
    pub nightly: bool,
}

const TKG_REPO: &str = "Frogging-Family/wine-tkg-git";
const TKG_WORKFLOW: u64 = 176599130;
const TKG_ARTIFACT: &str = "proton-tkg-build";

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn items(value: Option<&Value>) -> &[Value] {
    value
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn day(timestamp: Option<&str>) -> String {
    timestamp.unwrap_or_default().chars().take(10).collect()
}

fn sha256(value: &Value) -> Option<Checksum> {
    text(value, "digest")?
        .strip_prefix("sha256:")
        .map(|digest| Checksum::Sha256(digest.to_ascii_lowercase()))
}

fn is_build(tool: Tool, name: &str, v3: bool) -> bool {
    match tool {
        Tool::GeProton => name.ends_with("-x86_64.tar.gz"),
        Tool::Cachyos | Tool::Wineland => name.ends_with(if v3 {
            "-x86_64_v3.tar.xz"
        } else {
            "-x86_64.tar.xz"
        }),
        Tool::Boxtron => name == "boxtron.tar.xz",
        Tool::Roberta => name == "roberta.tar.xz",
        Tool::Luxtorpeda => name.ends_with(".tar.xz"),
        Tool::Tkg | Tool::SteamTinkerLaunch => false,
    }
}

fn stem(name: &str) -> &str {
    [".tar.gz", ".tar.xz"]
        .iter()
        .find_map(|extension| name.strip_suffix(extension))
        .unwrap_or(name)
}

fn parse_release(tool: Tool, release: &Value, v3: bool) -> Option<Release> {
    if release.get("draft").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let tag = text(release, "tag_name")?;
    let mut found = Release {
        tool,
        tag: tag.to_string(),
        stem: tag.to_string(),
        date: day(text(release, "published_at")),
        size: None,
        url: String::new(),
        checksum: None,
        nightly: release.get("prerelease").and_then(Value::as_bool) == Some(true),
    };
    if tool == Tool::SteamTinkerLaunch {
        found.url = text(release, "tarball_url")?.to_string();
        return Some(found);
    }
    let assets = items(release.get("assets"));
    let asset = assets
        .iter()
        .find(|asset| text(asset, "name").is_some_and(|name| is_build(tool, name, v3)))?;
    let name = text(asset, "name")?;
    let sums = [
        format!("{}.sha512sum", stem(name)),
        format!("{name}.sha512"),
    ];
    found.stem = stem(name).to_string();
    found.size = asset.get("size").and_then(Value::as_u64);
    found.url = text(asset, "browser_download_url")?.to_string();
    found.checksum = sha256(asset).or_else(|| {
        assets
            .iter()
            .find(|asset| {
                text(asset, "name").is_some_and(|name| sums.iter().any(|sum| sum == name))
            })
            .and_then(|asset| text(asset, "browser_download_url"))
            .map(|url| Checksum::Sha512Url(url.to_string()))
    });
    Some(found)
}

impl Tool {
    pub const ALL: [Tool; 8] = [
        Tool::GeProton,
        Tool::Cachyos,
        Tool::Tkg,
        Tool::Wineland,
        Tool::Boxtron,
        Tool::Luxtorpeda,
        Tool::Roberta,
        Tool::SteamTinkerLaunch,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Tool::GeProton => "GE-Proton",
            Tool::Cachyos => "Proton-CachyOS",
            Tool::Tkg => "Proton Tkg",
            Tool::Wineland => "Proton-Wineland",
            Tool::Boxtron => "Boxtron",
            Tool::Luxtorpeda => "Luxtorpeda",
            Tool::Roberta => "Roberta",
            Tool::SteamTinkerLaunch => "SteamTinkerLaunch",
        }
    }

    pub fn steam_only(self) -> bool {
        matches!(
            self,
            Tool::Boxtron | Tool::Luxtorpeda | Tool::Roberta | Tool::SteamTinkerLaunch
        )
    }

    fn releases_url(self) -> String {
        let repo = match self {
            Tool::GeProton => "GloriousEggroll/proton-ge-custom",
            Tool::Cachyos => "CachyOS/proton-cachyos",
            Tool::Tkg => TKG_REPO,
            Tool::Wineland => "nanomatters/proton-cachyos",
            Tool::Boxtron => "dreamer/boxtron",
            Tool::Roberta => "dreamer/roberta",
            Tool::SteamTinkerLaunch => "sonic2kk/steamtinkerlaunch",
            Tool::Luxtorpeda => {
                return "https://codeberg.org/api/v1/repos/luxtorpeda/luxtorpeda/releases?limit=30"
                    .into();
            }
        };
        format!("https://api.github.com/repos/{repo}/releases?per_page=30")
    }

    pub fn id(self) -> &'static str {
        match self {
            Tool::GeProton => "ge-proton",
            Tool::Cachyos => "proton-cachyos",
            Tool::Tkg => "proton-tkg",
            Tool::Wineland => "proton-wineland",
            Tool::Boxtron => "boxtron",
            Tool::Luxtorpeda => "luxtorpeda",
            Tool::Roberta => "roberta",
            Tool::SteamTinkerLaunch => "steamtinkerlaunch",
        }
    }
}

pub fn parse_releases(tool: Tool, payload: &Value, v3: bool) -> Vec<Release> {
    items(Some(payload))
        .iter()
        .filter_map(|release| parse_release(tool, release, v3))
        .collect()
}

pub fn latest_tkg_run(payload: &Value) -> Option<(u64, String)> {
    let run = items(payload.get("workflow_runs")).first()?;
    Some((run.get("id")?.as_u64()?, day(text(run, "created_at"))))
}

pub fn parse_tkg(artifacts: &Value, run: u64, date: &str) -> Option<Release> {
    let artifact = items(artifacts.get("artifacts")).iter().find(|artifact| {
        text(artifact, "name") == Some(TKG_ARTIFACT)
            && artifact.get("expired").and_then(Value::as_bool) != Some(true)
    })?;
    Some(Release {
        tool: Tool::Tkg,
        tag: format!("proton-tkg-{run}"),
        stem: format!("proton-tkg-{run}"),
        date: date.to_string(),
        size: artifact.get("size_in_bytes").and_then(Value::as_u64),
        url: format!("https://nightly.link/{TKG_REPO}/actions/runs/{run}/{TKG_ARTIFACT}.zip"),
        checksum: sha256(artifact),
        nightly: true,
    })
}

pub fn tool_of_folder(folder: &str) -> Option<Tool> {
    let name = folder.to_ascii_lowercase().replace('_', "-");
    if name.starts_with("ge-proton") {
        Some(Tool::GeProton)
    } else if name.contains("wineland") {
        Some(Tool::Wineland)
    } else if name.contains("cachyos") {
        Some(Tool::Cachyos)
    } else if name.starts_with("proton-tkg") {
        Some(Tool::Tkg)
    } else if name.starts_with("boxtron") {
        Some(Tool::Boxtron)
    } else if name.starts_with("luxtorpeda") {
        Some(Tool::Luxtorpeda)
    } else if name.starts_with("roberta") {
        Some(Tool::Roberta)
    } else if name.starts_with("steamtinkerlaunch") {
        Some(Tool::SteamTinkerLaunch)
    } else {
        None
    }
}

fn normalized(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let bare = lower.strip_prefix("proton-").unwrap_or(&lower);
    ["-x86_64_v3", "-x86_64"]
        .iter()
        .find_map(|arch| bare.strip_suffix(arch))
        .unwrap_or(bare)
        .to_string()
}

impl Release {
    pub fn is_installed_as(&self, folder: &str) -> bool {
        let folder = normalized(folder);
        folder == normalized(&self.stem) || folder == normalized(&self.tag)
    }
}

fn json(client: &reqwest::blocking::Client, url: &str) -> Result<Value, String> {
    super::install::get(client, url)?
        .json()
        .map_err(|error| error.to_string())
}

pub fn cpu_has_v3() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("bmi2")
            && std::arch::is_x86_feature_detected!("fma")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

pub fn fetch_releases(tool: Tool) -> Result<Vec<Release>, String> {
    let client = super::install::client()?;
    if tool == Tool::Tkg {
        let api = format!("https://api.github.com/repos/{TKG_REPO}/actions");
        let runs = json(
            &client,
            &format!("{api}/workflows/{TKG_WORKFLOW}/runs?status=success&per_page=1"),
        )?;
        let (run, date) = latest_tkg_run(&runs).ok_or("no finished build")?;
        let artifacts = json(&client, &format!("{api}/runs/{run}/artifacts"))?;
        return Ok(parse_tkg(&artifacts, run, &date).into_iter().collect());
    }
    let payload = json(&client, &tool.releases_url())?;
    Ok(parse_releases(tool, &payload, cpu_has_v3()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn asset(name: &str, digest: Option<&str>) -> Value {
        json!({
            "name": name,
            "size": 100,
            "digest": digest,
            "browser_download_url": format!("https://example.test/{name}"),
        })
    }

    fn release(tag: &str, prerelease: bool, assets: Vec<Value>) -> Value {
        json!({
            "tag_name": tag,
            "prerelease": prerelease,
            "draft": false,
            "published_at": "2026-12-26T02:56:17Z",
            "tarball_url": format!("https://example.test/tarball/{tag}"),
            "assets": assets,
        })
    }

    fn only(tool: Tool, payload: Value, v3: bool) -> Release {
        let mut found = parse_releases(tool, &payload, v3);
        assert_eq!(found.len(), 1, "{found:?}");
        found.remove(0)
    }

    #[test]
    #[ignore = "asks the real release hosts"]
    fn every_tool_lists_a_release() {
        for tool in Tool::ALL {
            let found = fetch_releases(tool).unwrap();
            let first = found.first().unwrap_or_else(|| panic!("{}", tool.label()));
            println!("{} {} {}", tool.label(), first.tag, first.url);
        }
    }

    #[test]
    fn ge_takes_the_x86_64_archive_and_its_digest() {
        let payload = json!([release(
            "GE-Proton11-20",
            false,
            vec![
                asset("GE-Proton11-20-aarch64.tar.gz", Some("sha256:aa")),
                asset("GE-Proton11-20-x86_64.sha512sum", Some("sha256:bb")),
                asset("GE-Proton11-20-x86_64.tar.gz", Some("sha256:CC")),
            ]
        )]);
        let found = only(Tool::GeProton, payload, true);
        assert_eq!(found.tag, "GE-Proton11-20");
        assert_eq!(found.stem, "GE-Proton11-20-x86_64");
        assert_eq!(found.date, "2026-12-26");
        assert_eq!(found.size, Some(100));
        assert_eq!(
            found.url,
            "https://example.test/GE-Proton11-20-x86_64.tar.gz"
        );
        assert_eq!(found.checksum, Some(Checksum::Sha256("cc".into())));
        assert!(!found.nightly);
    }

    fn cachy_assets() -> Vec<Value> {
        [
            "arm64",
            "x86_64-llvm",
            "x86_64",
            "x86_64_v3-llvm",
            "x86_64_v3",
        ]
        .iter()
        .map(|arch| {
            asset(
                &format!("proton-cachyos-11.0-20261221-base-246-gb9941ee7-{arch}.tar.xz"),
                Some("sha256:aa"),
            )
        })
        .collect()
    }

    #[test]
    fn cachyos_picks_the_build_for_the_cpu() {
        let payload = json!([release(
            "cachyos-11.0-20261221-nightly",
            true,
            cachy_assets()
        )]);
        let v3 = only(Tool::Cachyos, payload.clone(), true);
        let plain = only(Tool::Cachyos, payload, false);
        assert!(v3.stem.ends_with("gb9941ee7-x86_64_v3"), "{}", v3.stem);
        assert!(plain.stem.ends_with("gb9941ee7-x86_64"), "{}", plain.stem);
        assert!(v3.nightly);
    }

    #[test]
    fn wineland_ignores_the_wow64_build() {
        let payload = json!([release(
            "wineland-11.0-20261222",
            false,
            vec![
                asset("proton-wineland-11.0-20261222-x86_64_wow64.tar.xz", None),
                asset("proton-wineland-11.0-20261222-x86_64.sha512sum", None),
                asset("proton-wineland-11.0-20261222-x86_64.tar.xz", None),
            ]
        )]);
        let found = only(Tool::Wineland, payload, false);
        assert_eq!(found.stem, "proton-wineland-11.0-20261222-x86_64");
        assert_eq!(
            found.checksum,
            Some(Checksum::Sha512Url(
                "https://example.test/proton-wineland-11.0-20261222-x86_64.sha512sum".into()
            ))
        );
    }

    #[test]
    fn steam_tools_take_their_own_archive() {
        let boxtron = only(
            Tool::Boxtron,
            json!([release(
                "v0.5.4",
                false,
                vec![asset("boxtron.zip", None), asset("boxtron.tar.xz", None)]
            )]),
            true,
        );
        assert_eq!(boxtron.url, "https://example.test/boxtron.tar.xz");
        assert_eq!(boxtron.checksum, None);

        let lux = only(
            Tool::Luxtorpeda,
            json!([release(
                "v78.0.0",
                false,
                vec![
                    asset("luxtorpeda-v78.0.0.tar.xz", None),
                    asset("luxtorpeda-v78.0.0.tar.xz.sha512", None),
                ]
            )]),
            true,
        );
        assert_eq!(
            lux.checksum,
            Some(Checksum::Sha512Url(
                "https://example.test/luxtorpeda-v78.0.0.tar.xz.sha512".into()
            ))
        );

        let stl = only(
            Tool::SteamTinkerLaunch,
            json!([release("v12.12", false, vec![])]),
            true,
        );
        assert_eq!(stl.url, "https://example.test/tarball/v12.12");
        assert_eq!(stl.size, None);
    }

    #[test]
    fn releases_without_a_usable_build_and_drafts_are_skipped() {
        let mut draft = release(
            "GE-Proton11-21",
            false,
            vec![asset("GE-Proton11-21-x86_64.tar.gz", None)],
        );
        draft["draft"] = json!(true);
        let arm = release(
            "GE-Proton11-22",
            false,
            vec![asset("GE-Proton11-22-aarch64.tar.gz", None)],
        );
        assert!(parse_releases(Tool::GeProton, &json!([draft, arm]), true).is_empty());
        assert!(parse_releases(Tool::GeProton, &json!({"message": "rate limit"}), true).is_empty());
    }

    #[test]
    fn tkg_shows_the_latest_run_as_a_nightly_link() {
        let runs = json!({"workflow_runs": [
            {"id": 44008065219u64, "created_at": "2026-11-17T03:08:36Z"},
            {"id": 43933637025u64, "created_at": "2026-11-16T18:53:54Z"},
        ]});
        let (run, date) = latest_tkg_run(&runs).unwrap();
        assert_eq!((run, date.as_str()), (44008065219, "2026-11-17"));
        let artifacts = json!({"artifacts": [
            {"name": "proton-tkg-build", "size_in_bytes": 5, "digest": "sha256:ab", "expired": false}
        ]});
        let found = parse_tkg(&artifacts, run, &date).unwrap();
        assert_eq!(
            found.url,
            "https://nightly.link/Frogging-Family/wine-tkg-git/actions/runs/44008065219/proton-tkg-build.zip"
        );
        assert_eq!(found.stem, "proton-tkg-44008065219");
        assert_eq!(found.size, Some(5));
        assert_eq!(found.checksum, Some(Checksum::Sha256("ab".into())));
        let expired = json!({"artifacts": [{"name": "proton-tkg-build", "expired": true}]});
        assert!(parse_tkg(&expired, run, &date).is_none());
    }

    #[test]
    fn installed_folders_are_matched_to_tools_and_releases() {
        for (folder, tool) in [
            ("GE-Proton8-1", Tool::GeProton),
            ("GE-Proton11-20-x86_64", Tool::GeProton),
            (
                "proton-cachyos-11.0-20261205-base-11-g71774ced-x86_64",
                Tool::Cachyos,
            ),
            ("Proton-CachyOS Latest", Tool::Cachyos),
            ("proton-wineland-11.0-20261222-x86_64", Tool::Wineland),
            ("proton_tkg_10.0.r12", Tool::Tkg),
            ("boxtron", Tool::Boxtron),
            ("luxtorpeda", Tool::Luxtorpeda),
            ("roberta", Tool::Roberta),
            ("SteamTinkerLaunch", Tool::SteamTinkerLaunch),
        ] {
            assert_eq!(tool_of_folder(folder), Some(tool), "{folder}");
        }
        assert_eq!(tool_of_folder("UMU-Proton-11.0-2e-x86_64"), None);
        assert_eq!(tool_of_folder("LegacyRuntime"), None);

        let slr = only(
            Tool::Cachyos,
            json!([release(
                "cachyos-11.0-20261204-slr",
                false,
                vec![asset(
                    "proton-cachyos-11.0-20261204-slr-x86_64_v3.tar.xz",
                    None
                )]
            )]),
            true,
        );
        assert!(slr.is_installed_as("proton-cachyos-11.0-20261204-slr-x86_64"));
        assert!(slr.is_installed_as("cachyos-11.0-20261204-slr"));
        assert!(!slr.is_installed_as("proton-cachyos-11.0-20261205-slr-x86_64"));
    }

    proptest! {
        #[test]
        fn a_ge_build_matches_its_own_folder_and_no_other(a in 1u32..99, b in 1u32..99, c in 1u32..99) {
            let tag = format!("GE-Proton{a}-{b}");
            let found = only(
                Tool::GeProton,
                json!([release(&tag, false, vec![asset(&format!("{tag}-x86_64.tar.gz"), None)])]),
                true,
            );
            prop_assert!(found.is_installed_as(&tag));
            let folder = format!("{tag}-x86_64");
            prop_assert!(found.is_installed_as(&folder));
            prop_assert_eq!(found.is_installed_as(&format!("GE-Proton{a}-{c}")), b == c);
        }
    }
}

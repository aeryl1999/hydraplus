use super::releases::{Checksum, Release, Tool};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub const MARKER: &str = "hydraplus-tool.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Digest {
    Sha256(String),
    Sha512(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub tool: String,
    pub tag: String,
    pub stem: String,
    pub date: String,
    pub nightly: bool,
}

const STAGING: &str = ".hydraplus-staging-";
const CHUNK: usize = 256 * 1024;

pub fn read_marker(folder: &Path) -> Option<Marker> {
    serde_json::from_slice(&std::fs::read(folder.join(MARKER)).ok()?).ok()
}

pub fn sidecar_digest(text: &str) -> Option<Digest> {
    let sum = text.split_whitespace().next()?.to_ascii_lowercase();
    if !sum.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    match sum.len() {
        64 => Some(Digest::Sha256(sum)),
        128 => Some(Digest::Sha512(sum)),
        _ => None,
    }
}

fn error(context: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{context}: {error}")
}

struct Staging(PathBuf);

impl Staging {
    fn new(tools_dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(tools_dir).map_err(error("tools folder"))?;
        clear_dead_staging(tools_dir);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_nanos())
            .unwrap_or_default();
        let path = tools_dir.join(format!("{STAGING}{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(path.join("out")).map_err(error("staging folder"))?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clear_dead_staging(tools_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(tools_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|name| name.strip_prefix(STAGING))
            .and_then(|rest| rest.split('-').next())
        else {
            continue;
        };
        if !Path::new("/proc").join(pid).exists() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

enum Hasher {
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
}

impl Hasher {
    fn new(expected: Option<&Digest>) -> Option<Self> {
        use sha2::Digest as _;
        expected.map(|expected| match expected {
            Digest::Sha256(_) => Hasher::Sha256(sha2::Sha256::new()),
            Digest::Sha512(_) => Hasher::Sha512(sha2::Sha512::new()),
        })
    }

    fn update(&mut self, bytes: &[u8]) {
        use sha2::Digest as _;
        match self {
            Hasher::Sha256(hasher) => hasher.update(bytes),
            Hasher::Sha512(hasher) => hasher.update(bytes),
        }
    }

    fn finish(self) -> String {
        use sha2::Digest as _;
        match self {
            Hasher::Sha256(hasher) => format!("{:x}", hasher.finalize()),
            Hasher::Sha512(hasher) => format!("{:x}", hasher.finalize()),
        }
    }
}

struct Download<'a, R> {
    source: R,
    hasher: Option<Hasher>,
    done: u64,
    progress: &'a mut dyn FnMut(u64) -> bool,
}

impl<R: Read> Download<'_, R> {
    fn chunk(&mut self, buffer: &mut [u8]) -> Result<usize, String> {
        let read = loop {
            match self.source.read(buffer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => break result.map_err(error("download"))?,
            }
        };
        if let Some(hasher) = &mut self.hasher {
            hasher.update(&buffer[..read]);
        }
        self.done += read as u64;
        if !(self.progress)(self.done) {
            return Err("cancelled".into());
        }
        Ok(read)
    }

    fn verify(&mut self, expected: Option<&Digest>) -> Result<(), String> {
        let (Some(hasher), Some(Digest::Sha256(expected) | Digest::Sha512(expected))) =
            (self.hasher.take(), expected)
        else {
            return Ok(());
        };
        if !hasher.finish().eq_ignore_ascii_case(expected) {
            return Err("checksum does not match the release".into());
        }
        Ok(())
    }
}

fn decompressor(head: &[u8]) -> &'static [&'static str] {
    if head.starts_with(&[0x1f, 0x8b]) {
        &["-z"]
    } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        &["-I", "xz -T0"]
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        &["--zstd"]
    } else {
        &[]
    }
}

fn untar(
    staging: &Path,
    mut next: impl FnMut(&mut [u8]) -> Result<usize, String>,
) -> Result<(), String> {
    let mut buffer = vec![0; CHUNK];
    let mut filled = 0;
    while filled < 6 {
        match next(&mut buffer[filled..])? {
            0 => break,
            read => filled += read,
        }
    }
    let log = staging.join("tar.log");
    let mut tar = Command::new("tar")
        .args(["-x", "--no-same-owner"])
        .args(decompressor(&buffer[..filled]))
        .args(["-f", "-", "-C"])
        .arg(staging.join("out"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log).map_err(error("tar log"))?)
        .spawn()
        .map_err(error("tar"))?;
    let mut pipe = tar.stdin.take();
    let fed = (|| {
        while filled > 0 {
            if let Some(open) = &mut pipe {
                match open.write_all(&buffer[..filled]) {
                    Err(broken) if broken.kind() == std::io::ErrorKind::BrokenPipe => pipe = None,
                    result => result.map_err(error("unpacking"))?,
                }
            }
            filled = next(&mut buffer)?;
        }
        Ok::<_, String>(())
    })();
    drop(pipe);
    if fed.is_err() {
        let _ = tar.kill();
    }
    let status = tar.wait().map_err(error("tar"))?;
    fed?;
    if !status.success() {
        let log = std::fs::read_to_string(log).unwrap_or_default();
        return Err(format!(
            "unpacking failed: {}",
            log.lines().next().unwrap_or("not an archive")
        ));
    }
    Ok(())
}

fn unpack_zipped_tar(
    staging: &Path,
    download: &mut Download<impl Read>,
    digest: Option<&Digest>,
) -> Result<(), String> {
    let saved = staging.join("download.zip");
    let mut file = std::fs::File::create(&saved).map_err(error("download"))?;
    let mut buffer = vec![0; CHUNK];
    loop {
        match download.chunk(&mut buffer)? {
            0 => break,
            read => file.write_all(&buffer[..read]).map_err(error("download"))?,
        }
    }
    download.verify(digest)?;
    let file = std::fs::File::open(&saved).map_err(error("download"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|error| format!("zip: {error}"))?;
    let inner = (0..zip.len())
        .max_by_key(|&index| zip.by_index(index).map(|entry| entry.size()).unwrap_or(0))
        .ok_or("the zip is empty")?;
    let mut entry = zip
        .by_index(inner)
        .map_err(|error| format!("zip: {error}"))?;
    untar(staging, |buffer| {
        entry.read(buffer).map_err(error("unzipping"))
    })
}

fn only_folder(out: &Path) -> Option<PathBuf> {
    let mut entries = std::fs::read_dir(out).ok()?.flatten();
    let first = entries.next()?;
    let single = entries.next().is_none() && first.file_type().ok()?.is_dir();
    single.then(|| first.path())
}

fn folder_name(release: &Release, root: &Path, out: &Path) -> String {
    match release.tool {
        Tool::SteamTinkerLaunch => "SteamTinkerLaunch".into(),
        Tool::Boxtron | Tool::Luxtorpeda | Tool::Roberta => release.tool.id().into(),
        _ => root
            .file_name()
            .filter(|_| root != out)
            .and_then(|name| name.to_str())
            .unwrap_or(&release.stem)
            .to_string(),
    }
}

fn write_steam_manifests(folder: &Path) -> Result<(), String> {
    let tool = "\"compatibilitytools\"\n{\n  \"compat_tools\"\n  {\n    \"Proton-stl\"\n    {\n      \"install_path\" \".\"\n      \"display_name\" \"Steam Tinker Launch\"\n      \"from_oslist\" \"windows\"\n      \"to_oslist\" \"linux\"\n    }\n  }\n}\n";
    let manifest = "\"manifest\"\n{\n  \"commandline\" \"/steamtinkerlaunch run\"\n  \"commandline_waitforexitandrun\" \"/steamtinkerlaunch waitforexitandrun\"\n}\n";
    std::fs::write(folder.join("compatibilitytool.vdf"), tool).map_err(error("manifest"))?;
    std::fs::write(folder.join("toolmanifest.vdf"), manifest).map_err(error("manifest"))
}

fn place(
    release: &Release,
    root: &Path,
    name: String,
    tools_dir: &Path,
    staging: &Path,
) -> Result<PathBuf, String> {
    let mut target = tools_dir.join(&name);
    let replaces = release.tool.steam_only();
    let same = |folder: &Path| read_marker(folder).is_some_and(|marker| marker.tag == release.tag);
    if target.exists() && release.tool == Tool::Tkg && !same(&target) {
        target = tools_dir.join(format!("{name}-{}", release.tag));
    }
    if target.exists() && !replaces {
        return if same(&target) {
            Ok(target)
        } else {
            Err(format!("{name} is already installed"))
        };
    }
    let old = staging.join("old");
    let moved = target.exists();
    if moved {
        std::fs::rename(&target, &old).map_err(error("replacing"))?;
    }
    if let Err(failed) = std::fs::rename(root, &target) {
        if moved {
            let _ = std::fs::rename(&old, &target);
        }
        return Err(error("installing")(failed));
    }
    Ok(target)
}

pub fn install_from(
    source: impl Read,
    release: &Release,
    digest: Option<&Digest>,
    tools_dir: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<PathBuf, String> {
    let staging = Staging::new(tools_dir)?;
    let out = staging.0.join("out");
    let mut download = Download {
        source,
        hasher: Hasher::new(digest),
        done: 0,
        progress,
    };
    if release.tool == Tool::Tkg {
        unpack_zipped_tar(&staging.0, &mut download, digest)?;
    } else {
        untar(&staging.0, |buffer| download.chunk(buffer))?;
        download.verify(digest)?;
    }
    let root = only_folder(&out).unwrap_or_else(|| out.clone());
    let name = folder_name(release, &root, &out);
    if release.tool == Tool::SteamTinkerLaunch {
        write_steam_manifests(&root)?;
    }
    let marker = Marker {
        tool: release.tool.id().into(),
        tag: release.tag.clone(),
        stem: release.stem.clone(),
        date: release.date.clone(),
        nightly: release.nightly,
    };
    let marker = serde_json::to_vec(&marker).map_err(|error| error.to_string())?;
    std::fs::write(root.join(MARKER), marker).map_err(error("marker"))?;
    hydra_core::files::flush(&root).map_err(error("installing"))?;
    place(release, &root, name, tools_dir, &staging.0)
}

pub(super) fn client() -> Result<reqwest::blocking::Client, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(60))
        .user_agent("hydralauncher")
        .build()
        .map_err(|error| error.to_string())
}

pub(super) fn get(
    client: &reqwest::blocking::Client,
    url: &str,
) -> Result<reqwest::blocking::Response, String> {
    client
        .get(url)
        .send()
        .and_then(|response| response.error_for_status())
        .map_err(|error| error.to_string())
}

pub fn install(
    release: &Release,
    tools_dir: &Path,
    progress: &mut dyn FnMut(u64) -> bool,
) -> Result<PathBuf, String> {
    let client = client()?;
    let digest = match &release.checksum {
        None => None,
        Some(Checksum::Sha256(sum)) => Some(Digest::Sha256(sum.clone())),
        Some(Checksum::Sha512Url(url)) => {
            let text = get(&client, url)?
                .text()
                .map_err(|error| error.to_string())?;
            Some(sidecar_digest(&text).ok_or("the checksum file is unreadable")?)
        }
    };
    let response = get(&client, &release.url)?;
    install_from(response, release, digest.as_ref(), tools_dir, progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest as _;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "hydra-wine-install-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn tools(&self) -> PathBuf {
            self.0.join("tools")
        }

        fn archive(&self, flag: &str, top: &str, body: &str) -> Vec<u8> {
            let source = self.0.join("source");
            let _ = std::fs::remove_dir_all(&source);
            std::fs::create_dir_all(source.join(top)).unwrap();
            std::fs::write(source.join(top).join("proton"), body).unwrap();
            let out = self.0.join("archive");
            let status = Command::new("tar")
                .arg(format!("-c{flag}f"))
                .arg(&out)
                .arg("-C")
                .arg(&source)
                .arg(top)
                .status()
                .unwrap();
            assert!(status.success());
            std::fs::read(out).unwrap()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn release(tool: Tool, tag: &str) -> Release {
        Release {
            tool,
            tag: tag.into(),
            stem: format!("{tag}-x86_64"),
            date: "2026-12-26".into(),
            size: None,
            url: String::new(),
            checksum: None,
            nightly: false,
        }
    }

    fn sha256(bytes: &[u8]) -> Digest {
        Digest::Sha256(format!("{:x}", sha2::Sha256::digest(bytes)))
    }

    fn run(
        bytes: &[u8],
        release: &Release,
        digest: Option<&Digest>,
        tools: &Path,
    ) -> Result<PathBuf, String> {
        install_from(bytes, release, digest, tools, &mut |_| true)
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|found| {
                found
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn body(folder: &Path) -> String {
        std::fs::read_to_string(folder.join("proton")).unwrap()
    }

    #[test]
    fn a_checked_archive_is_installed_with_its_marker_and_nothing_else_stays() {
        let scratch = Scratch::new();
        let bytes = scratch.archive("z", "GE-Proton11-20-x86_64", "ge");
        let release = release(Tool::GeProton, "GE-Proton11-20");
        let mut seen = 0;
        let folder = install_from(
            &bytes[..],
            &release,
            Some(&sha256(&bytes)),
            &scratch.tools(),
            &mut |done| {
                seen = done;
                true
            },
        )
        .unwrap();
        assert_eq!(folder, scratch.tools().join("GE-Proton11-20-x86_64"));
        assert_eq!(body(&folder), "ge");
        assert_eq!(seen, bytes.len() as u64);
        assert_eq!(entries(&scratch.tools()), ["GE-Proton11-20-x86_64"]);
        let marker = read_marker(&folder).unwrap();
        assert_eq!(marker.tool, "ge-proton");
        assert_eq!(marker.tag, "GE-Proton11-20");
    }

    #[test]
    fn xz_archives_and_sha512_sums_work() {
        let scratch = Scratch::new();
        let bytes = scratch.archive("J", "proton-cachyos", "cachy");
        let sum = format!("{:x}  file.tar.xz\n", sha2::Sha512::digest(&bytes));
        let folder = run(
            &bytes,
            &release(Tool::Cachyos, "cachyos-11"),
            sidecar_digest(&sum).as_ref(),
            &scratch.tools(),
        )
        .unwrap();
        assert_eq!(body(&folder), "cachy");
        assert_eq!(sidecar_digest("<html>not found</html>"), None);
    }

    #[test]
    fn a_failed_download_leaves_nothing_behind() {
        let scratch = Scratch::new();
        let bytes = scratch.archive("z", "GE-Proton11-20-x86_64", &"ge".repeat(4000));
        let release = release(Tool::GeProton, "GE-Proton11-20");
        let wrong = Digest::Sha256("00".repeat(32));
        let tools = scratch.tools();
        assert!(
            run(&bytes, &release, Some(&wrong), &tools)
                .unwrap_err()
                .contains("checksum")
        );
        assert!(run(&bytes[..bytes.len() / 2], &release, None, &tools).is_err());
        assert!(run(b"<html>500</html>", &release, None, &tools).is_err());
        assert_eq!(
            install_from(&bytes[..], &release, None, &tools, &mut |_| false),
            Err("cancelled".to_string())
        );
        assert!(entries(&tools).is_empty(), "{:?}", entries(&tools));
    }

    #[test]
    fn an_existing_proton_folder_is_never_overwritten() {
        let scratch = Scratch::new();
        let tools = scratch.tools();
        let old = scratch.archive("z", "GE-Proton11-20-x86_64", "old");
        let new = scratch.archive("z", "GE-Proton11-20-x86_64", "new");
        let release_old = release(Tool::GeProton, "GE-Proton11-20");
        let folder = run(&old, &release_old, None, &tools).unwrap();
        assert_eq!(run(&new, &release_old, None, &tools).unwrap(), folder);
        assert!(run(&new, &release(Tool::GeProton, "other"), None, &tools).is_err());
        assert_eq!(body(&folder), "old");
        assert_eq!(entries(&tools).len(), 1);
    }

    #[test]
    fn a_newer_steam_tool_replaces_the_old_one() {
        let scratch = Scratch::new();
        let tools = scratch.tools();
        let old = scratch.archive("J", "boxtron", "old");
        let new = scratch.archive("J", "boxtron", "new");
        run(&old, &release(Tool::Boxtron, "v0.5.3"), None, &tools).unwrap();
        let folder = run(&new, &release(Tool::Boxtron, "v0.5.4"), None, &tools).unwrap();
        assert_eq!(body(&folder), "new");
        assert_eq!(entries(&tools), ["boxtron"]);
        assert_eq!(read_marker(&folder).unwrap().tag, "v0.5.4");
    }

    #[test]
    fn steamtinkerlaunch_becomes_a_compatibility_tool() {
        let scratch = Scratch::new();
        let bytes = scratch.archive("z", "sonic2kk-steamtinkerlaunch-abc123", "stl");
        let folder = run(
            &bytes,
            &release(Tool::SteamTinkerLaunch, "v12.12"),
            None,
            &scratch.tools(),
        )
        .unwrap();
        assert_eq!(folder, scratch.tools().join("SteamTinkerLaunch"));
        let tool = std::fs::read_to_string(folder.join("compatibilitytool.vdf")).unwrap();
        assert!(tool.contains("\"install_path\" \".\""));
        let manifest = std::fs::read_to_string(folder.join("toolmanifest.vdf")).unwrap();
        assert!(manifest.contains("\"/steamtinkerlaunch waitforexitandrun\""));
    }

    #[test]
    fn the_tkg_zip_is_unpacked_down_to_its_tar() {
        let scratch = Scratch::new();
        let tar = scratch.archive("", "proton_tkg_11.0", "tkg");
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        zip.start_file(
            "proton_tkg_11.0.tar",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(&tar).unwrap();
        let zip = zip.finish().unwrap().into_inner();
        let tools = scratch.tools();
        let folder = run(
            &zip,
            &release(Tool::Tkg, "proton-tkg-1"),
            Some(&sha256(&zip)),
            &tools,
        )
        .unwrap();
        assert_eq!(body(&folder), "tkg");
        assert_eq!(entries(&tools), ["proton_tkg_11.0"]);
        let second = run(&zip, &release(Tool::Tkg, "proton-tkg-2"), None, &tools).unwrap();
        assert_eq!(second, tools.join("proton_tkg_11.0-proton-tkg-2"));
    }

    #[test]
    fn staging_left_by_a_dead_run_is_cleared() {
        let scratch = Scratch::new();
        let tools = scratch.tools();
        let dead = tools.join(".hydraplus-staging-4294967000-1");
        let alive = tools.join(format!(".hydraplus-staging-{}-1", std::process::id()));
        std::fs::create_dir_all(&dead).unwrap();
        std::fs::create_dir_all(&alive).unwrap();
        let bytes = scratch.archive("z", "roberta", "r");
        run(&bytes, &release(Tool::Roberta, "v0.1.0"), None, &tools).unwrap();
        assert!(!dead.exists());
        assert!(alive.exists());
    }

    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut request = [0; 2048];
                let read = stream.read(&mut request).unwrap();
                let request = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = request.split_whitespace().nth(1).unwrap_or_default();
                let found = files.iter().find(|(name, _)| *name == path);
                let (status, body) = match found {
                    Some((_, body)) => ("200 OK", body.clone()),
                    None => ("404 Not Found", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        base
    }

    #[test]
    fn a_release_is_downloaded_and_checked_against_its_sum_file() {
        let scratch = Scratch::new();
        let bytes = scratch.archive("z", "GE-Proton11-20-x86_64", "ge");
        let sum = format!("{:x}  a.tar.gz\n", sha2::Sha512::digest(&bytes));
        let base = serve(vec![
            ("/a.tar.gz", bytes),
            ("/a.sha512sum", sum.into_bytes()),
            ("/bad.sha512sum", "0".repeat(128).into_bytes()),
        ]);
        let mut found = release(Tool::GeProton, "GE-Proton11-20");
        found.url = format!("{base}/a.tar.gz");
        found.checksum = Some(Checksum::Sha512Url(format!("{base}/bad.sha512sum")));
        assert!(
            install(&found, &scratch.tools(), &mut |_| true)
                .unwrap_err()
                .contains("checksum")
        );
        found.checksum = Some(Checksum::Sha512Url(format!("{base}/gone")));
        assert!(install(&found, &scratch.tools(), &mut |_| true).is_err());
        found.checksum = Some(Checksum::Sha512Url(format!("{base}/a.sha512sum")));
        let folder = install(&found, &scratch.tools(), &mut |_| true).unwrap();
        assert_eq!(body(&folder), "ge");
    }
}

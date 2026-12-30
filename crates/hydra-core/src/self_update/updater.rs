use std::path::{Path, PathBuf};

use reqwest::blocking::Client;
use reqwest::header::USER_AGENT;
use sha2::{Digest, Sha256};

use super::fetch::{self, Control, FetchError, Fetched, Want};
use super::handover;
use super::parts::{self, AssembleError, Part};
use super::zsync;
use super::{Asset, BuildLabel, Release, newer_release, parse_releases};

const SUMS: &str = "SHA256SUMS";
const DOWNLOADS: &str = "downloads";
const PAUSED: &str = "paused";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    Connection(String),
    Disk(String),
    Mismatch,
    NeedsPackage,
}

impl From<FetchError> for UpdateError {
    fn from(error: FetchError) -> Self {
        match error {
            FetchError::Connection(text) => Self::Connection(text),
            FetchError::Disk(text) => Self::Disk(text),
            FetchError::Mismatch => Self::Mismatch,
        }
    }
}

impl From<AssembleError> for UpdateError {
    fn from(error: AssembleError) -> Self {
        match error {
            AssembleError::Disk(text) => Self::Disk(text),
            AssembleError::Mismatch(_) => Self::Mismatch,
        }
    }
}

struct Item {
    name: String,
    url: String,
    sha256: String,
    size: u64,
}

struct Image {
    index: zsync::Index,
    url: String,
    sha256: String,
    total: u64,
    saved: u64,
    applied: bool,
}

enum What {
    Parts { parts: Vec<Part>, items: Vec<Item> },
    Image(Image),
}

pub struct Plan {
    pub label: BuildLabel,
    what: What,
}

impl Plan {
    pub fn total(&self) -> u64 {
        match &self.what {
            What::Parts { items, .. } => items.iter().map(|item| item.size).sum(),
            What::Image(image) => image.total,
        }
    }

    pub fn applied(&self) -> bool {
        matches!(&self.what, What::Image(image) if image.applied)
    }

    pub fn saved(&self, root: &Path) -> u64 {
        let items = match &self.what {
            What::Parts { items, .. } => items,
            What::Image(image) => return image.saved,
        };
        let folder = downloads(root, self.label);
        let length = |file: PathBuf| std::fs::metadata(file).map(|meta| meta.len()).ok();
        items
            .iter()
            .map(|item| {
                let file = folder.join(&item.name);
                length(file.clone())
                    .or_else(|| length(fetch::part_of(&file)))
                    .map_or(0, |have| have.min(item.size))
            })
            .sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    UpToDate,
    Available(BuildLabel),
    Paused(BuildLabel),
    Ready(BuildLabel),
    DidNotStart(BuildLabel),
}

fn connection(error: impl std::fmt::Display) -> UpdateError {
    UpdateError::Connection(error.to_string())
}

fn disk(error: std::io::Error) -> UpdateError {
    UpdateError::Disk(error.to_string())
}

fn read_bytes(client: &Client, url: &str) -> Result<Vec<u8>, UpdateError> {
    client
        .get(url)
        .header(USER_AGENT, "hydraplus")
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.bytes())
        .map(|bytes| bytes.to_vec())
        .map_err(connection)
}

fn read(client: &Client, url: &str) -> Result<String, UpdateError> {
    String::from_utf8(read_bytes(client, url)?).map_err(connection)
}

pub fn releases(client: &Client, url: &str) -> Result<Vec<Release>, UpdateError> {
    let payload = serde_json::from_str(&read(client, url)?).map_err(connection)?;
    Ok(parse_releases(&payload))
}

fn downloads(root: &Path, label: BuildLabel) -> PathBuf {
    root.join(DOWNLOADS).join(label.to_string())
}

pub fn discard(root: &Path) {
    let _ = std::fs::remove_dir_all(root.join(DOWNLOADS));
}

pub fn pause(root: &Path, label: BuildLabel) -> Result<(), UpdateError> {
    let folder = downloads(root, label);
    std::fs::create_dir_all(&folder).map_err(disk)?;
    std::fs::write(folder.join(PAUSED), "").map_err(disk)
}

pub fn forget(root: &Path, label: BuildLabel) {
    let _ = std::fs::remove_dir_all(root.join(label.to_string()));
}

pub fn settle(releases: &[Release], installed: BuildLabel, root: &Path) -> Found {
    let Some(release) = newer_release(releases, installed) else {
        return Found::UpToDate;
    };
    let label = release.label;
    if handover::failed(root) == Some(label) {
        Found::DidNotStart(label)
    } else if handover::choose(root, installed)
        .is_some_and(|folder| folder == root.join(label.to_string()))
    {
        Found::Ready(label)
    } else if downloads(root, label).join(PAUSED).exists() {
        Found::Paused(label)
    } else {
        Found::Available(label)
    }
}

fn asset<'a>(release: &'a Release, name: &str) -> Result<&'a Asset, UpdateError> {
    release
        .assets
        .iter()
        .find(|asset| asset.name == name)
        .ok_or(UpdateError::NeedsPackage)
}

pub fn plan(
    client: &Client,
    release: &Release,
    current: &Path,
    root: &Path,
) -> Result<Plan, UpdateError> {
    let label = release.label.to_string();
    let name = format!("hydraplus-{label}-parts.txt");
    let list_asset = asset(release, &name)?;
    let sums = fetch::checksums(&read(client, &asset(release, SUMS)?.url)?);
    let list = read(client, &list_asset.url)?;
    if sums.get(&name) != Some(&format!("{:x}", Sha256::digest(&list))) {
        return Err(UpdateError::Mismatch);
    }
    let parts = parts::parse_manifest(&list);
    if parts.is_empty() {
        return Err(UpdateError::Mismatch);
    }
    let items = parts::changed(&parts, current)
        .into_iter()
        .map(|part| {
            Ok(Item {
                name: part.name.clone(),
                url: asset(release, &part.asset(&label))?.url.clone(),
                sha256: part.sha256.clone(),
                size: part.size,
            })
        })
        .collect::<Result<_, UpdateError>>()?;
    let _ = std::fs::create_dir_all(root);
    Ok(Plan {
        label: release.label,
        what: What::Parts { parts, items },
    })
}

fn image_part(root: &Path, label: BuildLabel) -> PathBuf {
    downloads(root, label).join("image.part")
}

pub fn plan_appimage(
    client: &Client,
    release: &Release,
    appimage: &Path,
    root: &Path,
) -> Result<Plan, UpdateError> {
    let label = release.label;
    let name = format!("hydraplus-{label}-x86_64.AppImage");
    let control_name = format!("{name}.zsync");
    let image = asset(release, &name)?;
    let control = asset(release, &control_name)?;
    let sums = fetch::checksums(&read(client, &asset(release, SUMS)?.url)?);
    let sha256 = sums.get(&name).ok_or(UpdateError::NeedsPackage)?.clone();
    let control = read_bytes(client, &control.url)?;
    if sums.get(&control_name) != Some(&format!("{:x}", Sha256::digest(&control))) {
        return Err(UpdateError::Mismatch);
    }
    let index = zsync::Index::parse(&control).ok_or(UpdateError::Mismatch)?;
    let applied = fetch::matches(appimage, &sha256);
    let (total, saved) = if applied {
        (0, 0)
    } else {
        let seed = std::fs::read(appimage).map_err(disk)?;
        let work = index.survey(&seed, &image_part(root, label));
        (work.total, work.saved())
    };
    Ok(Plan {
        label,
        what: What::Image(Image {
            index,
            url: image.url.clone(),
            sha256,
            total,
            saved,
            applied,
        }),
    })
}

fn replace(new: &Path, appimage: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let appimage = std::fs::canonicalize(appimage)?;
    let mode = std::fs::metadata(&appimage)?.permissions().mode();
    let beside = crate::files::beside(&appimage, ".new");
    let moved = std::fs::copy(new, &beside)
        .and_then(|_| {
            std::fs::set_permissions(&beside, std::fs::Permissions::from_mode(mode | 0o100))
        })
        .and_then(|()| std::fs::File::open(&beside)?.sync_all())
        .and_then(|()| std::fs::rename(&beside, &appimage));
    if moved.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    moved
}

fn run_image(
    client: &Client,
    image: &Image,
    label: BuildLabel,
    appimage: &Path,
    root: &Path,
    progress: &mut dyn FnMut(u64, u64) -> Control,
) -> Result<Fetched, UpdateError> {
    if image.applied {
        return Ok(Fetched::Done);
    }
    let folder = downloads(root, label);
    std::fs::create_dir_all(&folder).map_err(disk)?;
    let _ = std::fs::remove_file(folder.join(PAUSED));
    let part = image_part(root, label);
    let seed = std::fs::read(appimage).map_err(disk)?;
    let work = image.index.survey(&seed, &part);
    let fetched = zsync::fetch(
        client,
        &image.index,
        &work,
        &seed,
        &Want {
            url: &image.url,
            size: image.index.length,
            sha256: &image.sha256,
        },
        &part,
        progress,
    )
    .inspect_err(|error| {
        if *error == FetchError::Mismatch {
            discard(root);
        }
    })?;
    match fetched {
        Fetched::Done => {
            let replaced = replace(&part, appimage).map_err(disk);
            discard(root);
            replaced?;
        }
        Fetched::Paused => std::fs::write(folder.join(PAUSED), "").map_err(disk)?,
        Fetched::Cancelled => discard(root),
    }
    Ok(fetched)
}

pub fn run(
    client: &Client,
    plan: &Plan,
    current: &Path,
    root: &Path,
    progress: &mut dyn FnMut(u64, u64) -> Control,
) -> Result<Fetched, UpdateError> {
    let (parts, items) = match &plan.what {
        What::Parts { parts, items } => (parts, items),
        What::Image(image) => {
            return run_image(client, image, plan.label, current, root, progress);
        }
    };
    let folder = downloads(root, plan.label);
    std::fs::create_dir_all(&folder).map_err(disk)?;
    let _ = std::fs::remove_file(folder.join(PAUSED));
    let total = plan.total();
    let mut done = 0;
    for item in items {
        let want = Want {
            url: &item.url,
            size: item.size,
            sha256: &item.sha256,
        };
        let fetched = fetch::fetch(client, &want, &folder.join(&item.name), &mut |have| {
            progress(done + have, total)
        })
        .inspect_err(|error| {
            if *error == FetchError::Mismatch {
                discard(root);
            }
        })?;
        match fetched {
            Fetched::Done => done += item.size,
            Fetched::Paused => {
                std::fs::write(folder.join(PAUSED), "").map_err(disk)?;
                return Ok(Fetched::Paused);
            }
            Fetched::Cancelled => {
                discard(root);
                return Ok(Fetched::Cancelled);
            }
        }
    }
    progress(done, total);
    let assembled = parts::assemble(parts, current, &folder, &root.join(plan.label.to_string()));
    discard(root);
    assembled?;
    Ok(Fetched::Done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::self_update::handover::{choose, set_ready};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydra-updater-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn serve(folder: PathBuf) -> (String, Arc<Mutex<Vec<String>>>) {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let name = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    line.clear();
                }
                seen.lock().unwrap().push(name.clone());
                let (status, body) = match std::fs::read(folder.join(&name)) {
                    Ok(body) => ("200 OK", body),
                    Err(_) => ("404 Not Found", Vec::new()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (url, asked)
    }

    fn app(base: &Path, program: &[u8]) {
        std::fs::create_dir_all(base.join("lib")).unwrap();
        std::fs::write(base.join("hydraplus"), program).unwrap();
        std::fs::write(base.join("lib/libx.so"), b"library").unwrap();
    }

    struct World {
        _scratch: Scratch,
        current: PathBuf,
        root: PathBuf,
        published: PathBuf,
        url: String,
        asked: Arc<Mutex<Vec<String>>>,
    }

    impl World {
        fn new() -> Self {
            let scratch = Scratch::new();
            let current = scratch.0.join("installed");
            let next = scratch.0.join("next");
            let published = scratch.0.join("published");
            app(&current, b"one");
            app(&next, b"two");
            std::fs::create_dir_all(&published).unwrap();
            let script =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/package/make-parts.py");
            assert!(
                Command::new("python3")
                    .arg("-I")
                    .arg(script)
                    .arg(&next)
                    .arg(&published)
                    .arg("v1.0.3")
                    .status()
                    .unwrap()
                    .success()
            );
            let manifest = std::fs::read(published.join("hydraplus-v1.0.3-parts.txt")).unwrap();
            std::fs::write(
                published.join("SHA256SUMS"),
                format!(
                    "{:x}  hydraplus-v1.0.3-parts.txt\n",
                    Sha256::digest(manifest)
                ),
            )
            .unwrap();
            let (url, asked) = serve(published.clone());
            let root = scratch.0.join("app");
            Self {
                _scratch: scratch,
                current,
                root,
                published,
                url,
                asked,
            }
        }

        fn release(&self) -> Release {
            release_of(&self.published, &self.url)
        }

        fn plan(&self) -> Result<Plan, UpdateError> {
            plan(&client(), &self.release(), &self.current, &self.root)
        }

        fn run(&self, plan: &Plan, control: Control) -> Result<Fetched, UpdateError> {
            run(&client(), plan, &self.current, &self.root, &mut |_, _| {
                control
            })
        }
    }

    fn release_of(published: &Path, url: &str) -> Release {
        let assets: Vec<_> = std::fs::read_dir(published)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let name = entry.file_name().into_string().unwrap();
                json!({
                    "name": name,
                    "size": entry.metadata().unwrap().len(),
                    "browser_download_url": format!("{url}/{name}"),
                })
            })
            .collect();
        parse_releases(&json!([{ "tag_name": "hydraplus-v1.0.3", "assets": assets }])).remove(0)
    }

    fn client() -> Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Client::new()
    }

    fn label(text: &str) -> BuildLabel {
        BuildLabel::parse(text).unwrap()
    }

    #[test]
    fn only_the_changed_parts_are_downloaded_and_the_new_version_is_ready() {
        let world = World::new();
        let plan = world.plan().unwrap();
        assert_eq!(world.run(&plan, Control::Go), Ok(Fetched::Done));
        let folder = choose(&world.root, label("v1.0.2")).unwrap();
        assert_eq!(std::fs::read(folder.join("hydraplus")).unwrap(), b"two");
        assert_eq!(
            std::fs::read(folder.join("lib/libx.so")).unwrap(),
            b"library"
        );
        let asked = world.asked.lock().unwrap();
        assert!(!asked.iter().any(|name| name.ends_with("part-lib.tar.zst")));
        assert!(!world.root.join("downloads").exists());
    }

    #[test]
    fn progress_counts_towards_the_size_of_the_changed_parts() {
        let world = World::new();
        let plan = world.plan().unwrap();
        let mut seen = Vec::new();
        run(
            &client(),
            &plan,
            &world.current,
            &world.root,
            &mut |done, total| {
                seen.push((done, total));
                Control::Go
            },
        )
        .unwrap();
        let total = plan.total();
        assert!(total > 0);
        assert_eq!(seen.first(), Some(&(0, total)));
        assert!(seen.iter().all(|(done, of)| *of == total && *done <= total));
        assert_eq!(seen.last(), Some(&(total, total)));
    }

    #[test]
    fn a_paused_download_is_remembered_and_can_resume() {
        let world = World::new();
        let plan = world.plan().unwrap();
        assert_eq!(world.run(&plan, Control::Pause), Ok(Fetched::Paused));
        let releases = [world.release()];
        assert_eq!(
            settle(&releases, label("v1.0.2"), &world.root),
            Found::Paused(label("v1.0.3"))
        );
        assert_eq!(world.run(&plan, Control::Go), Ok(Fetched::Done));
        assert_eq!(
            settle(&releases, label("v1.0.2"), &world.root),
            Found::Ready(label("v1.0.3"))
        );
    }

    #[test]
    fn what_is_already_saved_is_counted() {
        let world = World::new();
        let plan = world.plan().unwrap();
        assert_eq!(plan.saved(&world.root), 0);
        let folder = world.root.join("downloads/v1.0.3");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("hydraplus.part"), b"abc").unwrap();
        assert_eq!(plan.saved(&world.root), 3);
    }

    #[test]
    fn pausing_between_attempts_is_remembered_and_cancel_forgets_it() {
        let world = World::new();
        let releases = [world.release()];
        pause(&world.root, label("v1.0.3")).unwrap();
        assert_eq!(
            settle(&releases, label("v1.0.2"), &world.root),
            Found::Paused(label("v1.0.3"))
        );
        discard(&world.root);
        assert_eq!(
            settle(&releases, label("v1.0.2"), &world.root),
            Found::Available(label("v1.0.3"))
        );
    }

    #[test]
    fn a_version_that_did_not_start_can_be_tried_again() {
        let world = World::new();
        let releases = [world.release()];
        let folder = world.root.join("v1.0.3");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("failed"), "").unwrap();
        forget(&world.root, label("v1.0.3"));
        assert_eq!(
            settle(&releases, label("v1.0.2"), &world.root),
            Found::Available(label("v1.0.3"))
        );
    }

    #[test]
    fn a_cancelled_download_leaves_nothing() {
        let world = World::new();
        let plan = world.plan().unwrap();
        assert_eq!(world.run(&plan, Control::Cancel), Ok(Fetched::Cancelled));
        assert!(!world.root.join("downloads").exists());
        assert_eq!(
            settle(&[world.release()], label("v1.0.2"), &world.root),
            Found::Available(label("v1.0.3"))
        );
    }

    #[test]
    fn a_release_without_parts_needs_a_new_package() {
        let world = World::new();
        std::fs::remove_file(world.published.join("hydraplus-v1.0.3-parts.txt")).unwrap();
        assert_eq!(world.plan().err(), Some(UpdateError::NeedsPackage));
    }

    #[test]
    fn a_list_that_does_not_match_its_checksum_is_refused() {
        let world = World::new();
        let list = world.published.join("hydraplus-v1.0.3-parts.txt");
        let mut text = std::fs::read_to_string(&list).unwrap();
        text.push('\n');
        std::fs::write(&list, text).unwrap();
        assert_eq!(world.plan().err(), Some(UpdateError::Mismatch));
    }

    #[test]
    fn a_damaged_part_is_refused_and_nothing_is_installed() {
        let world = World::new();
        let plan = world.plan().unwrap();
        let part = world
            .published
            .join("hydraplus-v1.0.3-part-hydraplus.tar.zst");
        let mut bytes = std::fs::read(&part).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&part, bytes).unwrap();
        assert_eq!(world.run(&plan, Control::Go), Err(UpdateError::Mismatch));
        assert_eq!(choose(&world.root, label("v1.0.2")), None);
    }

    #[test]
    fn what_was_found_follows_the_folders_on_disk() {
        let world = World::new();
        let releases = [world.release()];
        let root = &world.root;
        assert_eq!(settle(&releases, label("v1.0.3"), root), Found::UpToDate);
        assert_eq!(
            settle(&releases, label("v1.0.2"), root),
            Found::Available(label("v1.0.3"))
        );
        let folder = root.join("v1.0.3");
        std::fs::create_dir_all(&folder).unwrap();
        set_ready(&folder).unwrap();
        assert_eq!(
            settle(&releases, label("v1.0.2"), root),
            Found::Ready(label("v1.0.3"))
        );
        std::fs::write(folder.join("failed"), "").unwrap();
        assert_eq!(
            settle(&releases, label("v1.0.2"), root),
            Found::DidNotStart(label("v1.0.3"))
        );
        assert_eq!(settle(&[], label("v1.0.2"), root), Found::UpToDate);
    }

    #[test]
    fn the_release_list_is_read_from_the_server() {
        let world = World::new();
        std::fs::write(
            world.published.join("releases"),
            json!([{ "tag_name": "hydraplus-v1.0.3" }]).to_string(),
        )
        .unwrap();
        let found = releases(&client(), &format!("{}/releases", world.url)).unwrap();
        assert_eq!(found[0].label, label("v1.0.3"));
        assert!(matches!(
            releases(&client(), &format!("{}/nothing", world.url)),
            Err(UpdateError::Connection(_))
        ));
    }

    const IMAGE: &str = "hydraplus-v1.0.3-x86_64.AppImage";

    struct ImageWorld {
        _scratch: Scratch,
        image: PathBuf,
        next: Vec<u8>,
        root: PathBuf,
        published: PathBuf,
        url: String,
    }

    impl ImageWorld {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let scratch = Scratch::new();
            let image = scratch.0.join("Hydra.AppImage");
            let published = scratch.0.join("published");
            std::fs::create_dir_all(&published).unwrap();
            let old: Vec<u8> = (0..100_000u32).map(|i| (i * 31 % 251) as u8).collect();
            let mut next = old.clone();
            next[40_000..40_100].fill(7);
            std::fs::write(&image, &old).unwrap();
            std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(published.join(IMAGE), &next).unwrap();
            let index = crate::self_update::zsync::tests::make(&next, 2048, 2, 2, 5);
            std::fs::write(published.join(format!("{IMAGE}.zsync")), &index).unwrap();
            std::fs::write(
                published.join("SHA256SUMS"),
                format!(
                    "{:x}  {IMAGE}\n{:x}  {IMAGE}.zsync\n",
                    Sha256::digest(&next),
                    Sha256::digest(&index)
                ),
            )
            .unwrap();
            let (url, _) = serve(published.clone());
            let root = scratch.0.join("app");
            Self {
                _scratch: scratch,
                image,
                next,
                root,
                published,
                url,
            }
        }

        fn release(&self) -> Release {
            release_of(&self.published, &self.url)
        }

        fn plan(&self) -> Result<Plan, UpdateError> {
            plan_appimage(&client(), &self.release(), &self.image, &self.root)
        }

        fn run(&self, plan: &Plan, control: Control) -> Result<Fetched, UpdateError> {
            run(&client(), plan, &self.image, &self.root, &mut |_, _| {
                control
            })
        }
    }

    #[test]
    fn an_appimage_is_replaced_under_its_name_and_stays_runnable() {
        use std::os::unix::fs::PermissionsExt;
        let world = ImageWorld::new();
        let plan = world.plan().unwrap();
        assert!(!plan.applied());
        assert!(
            plan.total() > 0 && plan.total() < 10_000,
            "{}",
            plan.total()
        );
        assert_eq!(world.run(&plan, Control::Go), Ok(Fetched::Done));
        assert_eq!(std::fs::read(&world.image).unwrap(), world.next);
        let mode = std::fs::metadata(&world.image)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
        assert!(!world.root.join("downloads").exists());
        let beside = std::fs::read_dir(world.image.parent().unwrap()).unwrap();
        assert!(
            !beside
                .flatten()
                .any(|entry| { entry.file_name().to_string_lossy().ends_with(".new") })
        );
        let again = world.plan().unwrap();
        assert!(again.applied());
        assert_eq!(again.total(), 0);
    }

    #[test]
    fn a_paused_appimage_download_is_remembered_and_can_resume() {
        let world = ImageWorld::new();
        let plan = world.plan().unwrap();
        assert_eq!(world.run(&plan, Control::Pause), Ok(Fetched::Paused));
        assert_eq!(
            settle(&[world.release()], label("v1.0.2"), &world.root),
            Found::Paused(label("v1.0.3"))
        );
        let plan = world.plan().unwrap();
        assert!(plan.saved(&world.root) <= plan.total());
        assert_eq!(world.run(&plan, Control::Go), Ok(Fetched::Done));
        assert_eq!(std::fs::read(&world.image).unwrap(), world.next);
    }

    #[test]
    fn a_damaged_appimage_download_leaves_the_old_one() {
        let world = ImageWorld::new();
        let old = std::fs::read(&world.image).unwrap();
        let plan = world.plan().unwrap();
        let mut bad = world.next.clone();
        bad[40_050] ^= 1;
        std::fs::write(world.published.join(IMAGE), bad).unwrap();
        assert_eq!(world.run(&plan, Control::Go), Err(UpdateError::Mismatch));
        assert_eq!(std::fs::read(&world.image).unwrap(), old);
        assert!(!world.root.join("downloads").exists());
    }

    #[test]
    fn a_release_without_a_zsync_file_needs_a_new_appimage() {
        let world = ImageWorld::new();
        std::fs::remove_file(world.published.join(format!("{IMAGE}.zsync"))).unwrap();
        assert_eq!(world.plan().err(), Some(UpdateError::NeedsPackage));
    }

    #[test]
    fn a_zsync_file_that_does_not_match_its_checksum_is_refused() {
        let world = ImageWorld::new();
        let file = world.published.join(format!("{IMAGE}.zsync"));
        let mut bytes = std::fs::read(&file).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        assert_eq!(world.plan().err(), Some(UpdateError::Mismatch));
    }
}

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::{RANGE, USER_AGENT};
use sha2::{Digest, Sha256};

const CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Go,
    Pause,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetched {
    Done,
    Paused,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchError {
    Connection(String),
    Disk(String),
    Mismatch,
}

pub struct Want<'a> {
    pub url: &'a str,
    pub size: u64,
    pub sha256: &'a str,
}

pub fn part_of(file: &Path) -> PathBuf {
    crate::files::beside(file, ".part")
}

fn disk(error: std::io::Error) -> FetchError {
    FetchError::Disk(error.to_string())
}

fn connection(error: impl std::fmt::Display) -> FetchError {
    FetchError::Connection(error.to_string())
}

pub fn matches(file: &Path, sha256: &str) -> bool {
    let Ok(mut file) = File::open(file) else {
        return false;
    };
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).is_ok()
        && format!("{:x}", hasher.finalize()).eq_ignore_ascii_case(sha256)
}

pub fn fetch(
    client: &Client,
    want: &Want,
    file: &Path,
    progress: &mut dyn FnMut(u64) -> Control,
) -> Result<Fetched, FetchError> {
    if matches(file, want.sha256) {
        return Ok(Fetched::Done);
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder).map_err(disk)?;
    }
    let part = part_of(file);
    let mut have = std::fs::metadata(&part).map_or(0, |meta| meta.len());
    if have > want.size {
        have = 0;
    }
    if have < want.size || want.size == 0 {
        let mut request = client.get(want.url).header(USER_AGENT, "hydraplus");
        if have > 0 {
            request = request.header(RANGE, format!("bytes={have}-"));
        }
        let mut response = request
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(connection)?;
        if response.status() != StatusCode::PARTIAL_CONTENT {
            have = 0;
        }
        let mut out = OpenOptions::new()
            .create(true)
            .write(true)
            .append(have > 0)
            .truncate(have == 0)
            .open(&part)
            .map_err(disk)?;
        let mut buffer = vec![0; CHUNK];
        loop {
            match progress(have) {
                Control::Go => {}
                Control::Pause => return Ok(Fetched::Paused),
                Control::Cancel => {
                    drop(out);
                    std::fs::remove_file(&part).map_err(disk)?;
                    return Ok(Fetched::Cancelled);
                }
            }
            let read = response.read(&mut buffer).map_err(connection)?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read]).map_err(disk)?;
            have += read as u64;
        }
        if have < want.size {
            return Err(FetchError::Connection("the download ended early".into()));
        }
    }
    if !matches(&part, want.sha256) {
        std::fs::remove_file(&part).map_err(disk)?;
        return Err(FetchError::Mismatch);
    }
    std::fs::rename(&part, file).map_err(disk)?;
    Ok(Fetched::Done)
}

pub fn checksums(list: &str) -> HashMap<String, String> {
    list.lines()
        .filter_map(|line| {
            let (sum, name) = line.split_once(' ')?;
            let name = name.trim_start_matches([' ', '*']).trim_end();
            (sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()) && !name.is_empty())
                .then(|| (name.to_string(), sum.to_ascii_lowercase()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct Server {
        url: String,
        ranges: Arc<Mutex<Vec<Option<u64>>>>,
        cut: Arc<AtomicUsize>,
    }

    fn serve(body: Vec<u8>, honours_ranges: bool) -> Server {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let ranges = Arc::new(Mutex::new(Vec::new()));
        let cut = Arc::new(AtomicUsize::new(usize::MAX));
        let (seen, limit) = (ranges.clone(), cut.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut range = None;
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("range: bytes=") {
                        range = value.trim().trim_end_matches('-').parse::<u64>().ok();
                    }
                    line.clear();
                }
                seen.lock().unwrap().push(range);
                let start = match range {
                    Some(start) if honours_ranges => start as usize,
                    _ => 0,
                };
                let status = if start > 0 {
                    "206 Partial Content"
                } else {
                    "200 OK"
                };
                let rest = &body[start..];
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                );
                let sent = rest.len().min(limit.swap(usize::MAX, Ordering::SeqCst));
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&rest[..sent]);
            }
        });
        Server { url, ranges, cut }
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydra-self-update-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("update")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn body(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn sum(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn get(
        server: &Server,
        folder: &Folder,
        bytes: &[u8],
        control: Control,
    ) -> Result<Fetched, FetchError> {
        let want = Want {
            url: &server.url,
            size: bytes.len() as u64,
            sha256: &sum(bytes),
        };
        fetch(
            &reqwest::blocking::Client::new(),
            &want,
            &folder.file(),
            &mut |_| control,
        )
    }

    #[test]
    fn a_checked_download_lands_under_its_name() {
        let bytes = body(200_000);
        let server = serve(bytes.clone(), true);
        let folder = Folder::new();
        let mut seen = Vec::new();
        let want = Want {
            url: &server.url,
            size: bytes.len() as u64,
            sha256: &sum(&bytes).to_uppercase(),
        };
        let got = fetch(
            &reqwest::blocking::Client::new(),
            &want,
            &folder.file(),
            &mut |done| {
                seen.push(done);
                Control::Go
            },
        );
        assert_eq!(got, Ok(Fetched::Done));
        assert_eq!(std::fs::read(folder.file()).unwrap(), bytes);
        assert_eq!(seen.last(), Some(&200_000));
        assert!(!part_of(&folder.file()).exists());
    }

    #[test]
    fn a_file_already_there_is_not_fetched_again() {
        let bytes = body(1000);
        let server = serve(bytes.clone(), true);
        let folder = Folder::new();
        get(&server, &folder, &bytes, Control::Go).unwrap();
        assert_eq!(
            get(&server, &folder, &bytes, Control::Go),
            Ok(Fetched::Done)
        );
        assert_eq!(server.ranges.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_dropped_connection_keeps_what_arrived_and_resumes() {
        let bytes = body(200_000);
        let server = serve(bytes.clone(), true);
        let folder = Folder::new();
        server.cut.store(70_000, Ordering::SeqCst);
        let first = get(&server, &folder, &bytes, Control::Go);
        assert!(matches!(first, Err(FetchError::Connection(_))), "{first:?}");
        assert_eq!(
            get(&server, &folder, &bytes, Control::Go),
            Ok(Fetched::Done)
        );
        assert_eq!(std::fs::read(folder.file()).unwrap(), bytes);
        assert_eq!(*server.ranges.lock().unwrap(), [None, Some(70_000)]);
    }

    #[test]
    fn a_server_that_ignores_the_range_starts_over() {
        let bytes = body(200_000);
        let server = serve(bytes.clone(), false);
        let folder = Folder::new();
        server.cut.store(70_000, Ordering::SeqCst);
        get(&server, &folder, &bytes, Control::Go).unwrap_err();
        assert_eq!(
            get(&server, &folder, &bytes, Control::Go),
            Ok(Fetched::Done)
        );
        assert_eq!(std::fs::read(folder.file()).unwrap(), bytes);
    }

    #[test]
    fn pause_keeps_the_part_and_cancel_removes_it() {
        let bytes = body(200_000);
        let server = serve(bytes.clone(), true);
        let folder = Folder::new();
        assert_eq!(
            get(&server, &folder, &bytes, Control::Pause),
            Ok(Fetched::Paused)
        );
        assert!(part_of(&folder.file()).exists());
        assert!(!folder.file().exists());
        assert_eq!(
            get(&server, &folder, &bytes, Control::Cancel),
            Ok(Fetched::Cancelled)
        );
        assert!(!part_of(&folder.file()).exists());
    }

    #[test]
    fn a_wrong_checksum_deletes_the_download() {
        let bytes = body(5000);
        let server = serve(bytes.clone(), true);
        let folder = Folder::new();
        let want = Want {
            url: &server.url,
            size: 5000,
            sha256: &sum(b"something else"),
        };
        let got = fetch(
            &reqwest::blocking::Client::new(),
            &want,
            &folder.file(),
            &mut |_| Control::Go,
        );
        assert_eq!(got, Err(FetchError::Mismatch));
        assert!(!folder.file().exists());
        assert!(!part_of(&folder.file()).exists());
    }

    #[test]
    fn the_checksum_list_is_read_by_file_name() {
        let one = "a".repeat(64);
        let two = "B".repeat(64);
        let sums = checksums(&format!(
            "{one}  app.AppImage\n{two} *lib/x.so\nnot a line\n"
        ));
        assert_eq!(sums.len(), 2);
        assert_eq!(sums["app.AppImage"], one);
        assert_eq!(sums["lib/x.so"], two.to_lowercase());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        #[test]
        fn resuming_from_any_point_gives_the_whole_file(size in 1usize..100_000, at in 0.0f64..1.0) {
            let bytes = body(size);
            let server = serve(bytes.clone(), true);
            let folder = Folder::new();
            server.cut.store((size as f64 * at) as usize, Ordering::SeqCst);
            get(&server, &folder, &bytes, Control::Go).unwrap_err();
            prop_assert_eq!(get(&server, &folder, &bytes, Control::Go), Ok(Fetched::Done));
            prop_assert_eq!(std::fs::read(folder.file()).unwrap(), bytes);
        }
    }
}

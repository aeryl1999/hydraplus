use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::Path;

use md4::{Digest, Md4};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use reqwest::header::{RANGE, USER_AGENT};

use super::fetch::{self, Control, FetchError, Fetched, Want};

const CHUNK: usize = 64 * 1024;
const GAP: u64 = 64 * 1024;
const LARGEST_FILE: u64 = 4 << 30;
const LARGEST_BLOCK: usize = 1 << 20;
const FILTER_BITS: u32 = 20;

struct Block {
    weak: u32,
    strong: [u8; 16],
}

pub struct Index {
    pub length: u64,
    blocksize: usize,
    sequence: usize,
    mask: u32,
    strong_bytes: usize,
    blocks: Vec<Block>,
}

pub struct Work {
    pub total: u64,
    sources: Vec<Option<usize>>,
    present: Vec<bool>,
    ranges: Vec<Range<u64>>,
}

impl Work {
    pub fn saved(&self) -> u64 {
        self.total.saturating_sub(length_of(&self.ranges))
    }
}

fn length_of(ranges: &[Range<u64>]) -> u64 {
    ranges.iter().map(|range| range.end - range.start).sum()
}

#[derive(Clone, Copy)]
struct Rolling {
    a: u16,
    b: u16,
}

impl Rolling {
    fn of(window: &[u8]) -> Self {
        let mut sum = Self { a: 0, b: 0 };
        for &byte in window {
            sum.a = sum.a.wrapping_add(byte.into());
            sum.b = sum.b.wrapping_add(sum.a);
        }
        sum
    }

    fn roll(&mut self, out: u8, into: u8, size: usize) {
        self.a = self.a.wrapping_sub(out.into()).wrapping_add(into.into());
        self.b = self
            .b
            .wrapping_sub((size as u16).wrapping_mul(out.into()))
            .wrapping_add(self.a);
    }

    fn value(self) -> u32 {
        u32::from(self.a) << 16 | u32::from(self.b)
    }
}

fn spot(key: (u32, u32)) -> usize {
    let mixed = key.0.wrapping_mul(0x9E37_79B1) ^ key.1.wrapping_mul(0x85EB_CA6B);
    (mixed >> (32 - FILTER_BITS)) as usize
}

fn padded(data: &[u8], at: usize, size: usize) -> Vec<u8> {
    let mut block = data
        .get(at..data.len().min(at + size))
        .map_or_else(Vec::new, <[u8]>::to_vec);
    block.resize(size, 0);
    block
}

impl Index {
    pub fn parse(file: &[u8]) -> Option<Self> {
        let end = file.windows(2).position(|pair| pair == b"\n\n")?;
        let header: HashMap<&str, &str> = std::str::from_utf8(&file[..end])
            .ok()?
            .lines()
            .filter_map(|line| line.split_once(": "))
            .collect();
        header.get("zsync")?;
        let blocksize: usize = header.get("Blocksize")?.parse().ok()?;
        let length: u64 = header.get("Length")?.parse().ok()?;
        let mut lengths = header.get("Hash-Lengths")?.split(',').map(str::parse);
        let mut next = || -> Option<usize> { lengths.next()?.ok() };
        let (sequence, weak_bytes, strong_bytes) = (next()?, next()?, next()?);
        if !(1..=LARGEST_BLOCK).contains(&blocksize)
            || !(1..=LARGEST_FILE).contains(&length)
            || !(1..=2).contains(&sequence)
            || !(1..=4).contains(&weak_bytes)
            || !(3..=16).contains(&strong_bytes)
        {
            return None;
        }
        let entry = weak_bytes + strong_bytes;
        let sums = &file[end + 2..];
        let count = usize::try_from(length.div_ceil(blocksize as u64)).ok()?;
        if Some(sums.len()) != count.checked_mul(entry) {
            return None;
        }
        let blocks = sums
            .chunks_exact(entry)
            .map(|sums| {
                let mut weak = [0; 4];
                weak[4 - weak_bytes..].copy_from_slice(&sums[..weak_bytes]);
                let mut strong = [0; 16];
                strong[..strong_bytes].copy_from_slice(&sums[weak_bytes..]);
                Block {
                    weak: u32::from_be_bytes(weak),
                    strong,
                }
            })
            .collect();
        Some(Self {
            length,
            blocksize,
            sequence,
            mask: u32::MAX >> (32 - 8 * weak_bytes),
            strong_bytes,
            blocks,
        })
    }

    fn strong_matches(&self, block: usize, digest: &[u8]) -> bool {
        digest[..self.strong_bytes] == self.blocks[block].strong[..self.strong_bytes]
    }

    fn matches(&self, block: usize, window: &[u8]) -> bool {
        Rolling::of(window).value() & self.mask == self.blocks[block].weak
            && self.strong_matches(block, &Md4::digest(window))
    }

    fn key(&self, block: usize) -> (u32, u32) {
        let next = if self.sequence == 2 {
            self.blocks.get(block + 1).map_or(0, |next| next.weak)
        } else {
            0
        };
        (self.blocks[block].weak, next)
    }

    fn extend(&self, data: &[u8], offset: usize, after: usize, sources: &mut [Option<usize>]) {
        let size = self.blocksize;
        let Some(mut at) = sources[after].map(|source| source - offset + size) else {
            return;
        };
        for (block, source) in sources.iter_mut().enumerate().skip(after + 1) {
            if source.is_some() || at >= data.len() || !self.matches(block, &padded(data, at, size))
            {
                return;
            }
            *source = Some(offset + at);
            at += size;
        }
    }

    fn scan(
        &self,
        data: &[u8],
        offset: usize,
        wanted: &mut HashMap<(u32, u32), Vec<usize>>,
        sources: &mut [Option<usize>],
    ) {
        let size = self.blocksize;
        let span = self.sequence * size;
        if data.len() < span {
            return;
        }
        let pairs = self.sequence == 2;
        let mut filter = vec![0u64; 1 << (FILTER_BITS - 6)];
        for &key in wanted.keys() {
            filter[spot(key) / 64] |= 1 << (spot(key) % 64);
        }
        let mut sum = Rolling::of(&data[..size]);
        let mut next = Rolling::of(&data[span - size..span]);
        for at in 0..=data.len() - span {
            if at > 0 {
                sum.roll(data[at - 1], data[at + size - 1], size);
                if pairs {
                    next.roll(data[at + size - 1], data[at + span - 1], size);
                }
            }
            if wanted.is_empty() {
                return;
            }
            let follower = if pairs { next.value() & self.mask } else { 0 };
            let key = (sum.value() & self.mask, follower);
            if filter[spot(key) / 64] & (1 << (spot(key) % 64)) == 0 {
                continue;
            }
            let Some(candidates) = wanted.get_mut(&key) else {
                continue;
            };
            let digest = Md4::digest(&data[at..at + size]);
            let mut following = None;
            let mut matched = Vec::new();
            candidates.retain(|&block| {
                if sources[block].is_some() {
                    return false;
                }
                let found = self.strong_matches(block, &digest)
                    && (!pairs
                        || self.strong_matches(
                            block + 1,
                            following
                                .get_or_insert_with(|| Md4::digest(&data[at + size..at + span])),
                        ));
                if found {
                    matched.push(block);
                }
                !found
            });
            if candidates.is_empty() {
                wanted.remove(&key);
            }
            for &block in &matched {
                sources[block] = Some(offset + at);
            }
            for block in matched {
                self.extend(data, offset, block, sources);
            }
        }
    }

    fn scan_last(&self, data: &[u8], offset: usize, sources: &mut [Option<usize>]) {
        let size = self.blocksize;
        let last = self.blocks.len() - 1;
        if sources[last].is_some() || data.len() < size {
            return;
        }
        let mut sum = Rolling::of(&data[..size]);
        for at in 0..=data.len() - size {
            if at > 0 {
                sum.roll(data[at - 1], data[at + size - 1], size);
            }
            if sum.value() & self.mask == self.blocks[last].weak
                && self.strong_matches(last, &Md4::digest(&data[at..at + size]))
            {
                sources[last] = Some(offset + at);
                return;
            }
        }
    }

    pub fn find(&self, seed: &[u8]) -> Vec<Option<usize>> {
        let count = self.blocks.len();
        let alone = if self.sequence == 2 { count - 1 } else { count };
        let mut wanted: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
        for block in 0..alone {
            wanted.entry(self.key(block)).or_default().push(block);
        }
        let mut sources = vec![None; count];
        self.scan(seed, 0, &mut wanted, &mut sources);
        let from = seed.len().saturating_sub(2 * self.blocksize);
        let mut tail = seed[from..].to_vec();
        tail.resize(tail.len() + 2 * self.blocksize, 0);
        self.scan(&tail, from, &mut wanted, &mut sources);
        if alone < count {
            self.scan_last(seed, 0, &mut sources);
            self.scan_last(&tail, from, &mut sources);
        }
        sources
    }

    fn span(&self, block: usize) -> Range<u64> {
        let start = block as u64 * self.blocksize as u64;
        start..self.length.min(start + self.blocksize as u64)
    }

    fn ranges(&self, missing: impl Fn(usize) -> bool) -> Vec<Range<u64>> {
        let mut ranges: Vec<Range<u64>> = Vec::new();
        for block in (0..self.blocks.len()).filter(|&block| missing(block)) {
            let span = self.span(block);
            match ranges.last_mut() {
                Some(last) if span.start - last.end <= GAP => last.end = span.end,
                _ => ranges.push(span),
            }
        }
        ranges
    }

    fn present(&self, part: &Path) -> Vec<bool> {
        let mut present = vec![false; self.blocks.len()];
        let Ok(mut file) = File::open(part) else {
            return present;
        };
        let mut block = vec![0; self.blocksize];
        for (at, present) in present.iter_mut().enumerate() {
            let span = self.span(at);
            let size = (span.end - span.start) as usize;
            block.fill(0);
            if file.read_exact(&mut block[..size]).is_err() {
                break;
            }
            *present = self.strong_matches(at, &Md4::digest(&block));
        }
        present
    }

    pub fn survey(&self, seed: &[u8], part: &Path) -> Work {
        let sources = self.find(seed);
        let present = self.present(part);
        let total = length_of(&self.ranges(|block| sources[block].is_none()));
        let ranges = self.ranges(|block| sources[block].is_none() && !present[block]);
        Work {
            total,
            sources,
            present,
            ranges,
        }
    }
}

fn disk(error: std::io::Error) -> FetchError {
    FetchError::Disk(error.to_string())
}

fn connection(error: impl std::fmt::Display) -> FetchError {
    FetchError::Connection(error.to_string())
}

fn write_at(file: &mut File, at: u64, bytes: &[u8]) -> Result<(), FetchError> {
    file.seek(SeekFrom::Start(at))
        .and_then(|_| file.write_all(bytes))
        .map_err(disk)
}

pub fn fetch(
    client: &Client,
    index: &Index,
    work: &Work,
    seed: &[u8],
    want: &Want,
    part: &Path,
    progress: &mut dyn FnMut(u64, u64) -> Control,
) -> Result<Fetched, FetchError> {
    let mut out = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(part)
        .map_err(disk)?;
    out.set_len(index.length).map_err(disk)?;
    for (block, source) in work.sources.iter().enumerate() {
        if let Some(from) = *source
            && !work.present[block]
        {
            let span = index.span(block);
            let bytes = padded(seed, from, index.blocksize);
            write_at(
                &mut out,
                span.start,
                &bytes[..(span.end - span.start) as usize],
            )?;
        }
    }
    let mut done = work.saved();
    let mut buffer = vec![0; CHUNK];
    for range in &work.ranges {
        let mut response = client
            .get(want.url)
            .header(USER_AGENT, "hydraplus")
            .header(RANGE, format!("bytes={}-{}", range.start, range.end - 1))
            .send()
            .and_then(|response| response.error_for_status())
            .map_err(connection)?;
        let whole = response.status() != StatusCode::PARTIAL_CONTENT;
        let (mut at, end) = if whole {
            (0, index.length)
        } else {
            (range.start, range.end)
        };
        while at < end {
            match progress(done.min(work.total), work.total) {
                Control::Go => {}
                Control::Pause => return Ok(Fetched::Paused),
                Control::Cancel => {
                    drop(out);
                    std::fs::remove_file(part).map_err(disk)?;
                    return Ok(Fetched::Cancelled);
                }
            }
            let room = buffer.len().min((end - at) as usize);
            let read = response.read(&mut buffer[..room]).map_err(connection)?;
            if read == 0 {
                return Err(FetchError::Connection("the download ended early".into()));
            }
            write_at(&mut out, at, &buffer[..read])?;
            at += read as u64;
            done += read as u64;
        }
        if whole {
            break;
        }
    }
    progress(work.total, work.total);
    drop(out);
    if !fetch::matches(part, want.sha256) {
        std::fs::remove_file(part).map_err(disk)?;
        return Err(FetchError::Mismatch);
    }
    Ok(Fetched::Done)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use md4::Md4;
    use proptest::prelude::*;
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    const FROM_ZSYNCMAKE: &str = "7a73796e633a20302e362e320a46696c656e616d653a206e65772e62696e0a4d54696d653a205765642c2033302044656320323032362030373a35383a3438202b303030300a426c6f636b73697a653a20323034380a4c656e6774683a2032303030300a486173682d4c656e677468733a20322c322c330a55524c3a206e65772e62696e0a5348412d313a20336435646537316131653633623535313032306461336166323363303434633666363132303533390a0a23505b15d6af107903d35bd0f023f1a490947b367350ef17239210259ca48883bd4790ad4c81f085954c668b0c9efd7379b0";

    fn golden() -> Vec<u8> {
        (0..FROM_ZSYNCMAKE.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&FROM_ZSYNCMAKE[at..at + 2], 16).unwrap())
            .collect()
    }

    fn golden_data() -> Vec<u8> {
        (0..20000usize)
            .map(|i| ((i * 31 + i / 251) % 256) as u8)
            .collect()
    }

    fn noise(size: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        (0..size)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    pub(crate) fn make(
        data: &[u8],
        blocksize: usize,
        seq: usize,
        weak: usize,
        strong: usize,
    ) -> Vec<u8> {
        let mut file = format!(
            "zsync: 0.6.2\nBlocksize: {blocksize}\nLength: {}\nHash-Lengths: {seq},{weak},{strong}\nURL: x\n\n",
            data.len()
        )
        .into_bytes();
        for chunk in data.chunks(blocksize) {
            let mut block = chunk.to_vec();
            block.resize(blocksize, 0);
            let (mut a, mut b) = (0u16, 0u16);
            for (i, &byte) in block.iter().enumerate() {
                a = a.wrapping_add(byte.into());
                b = b.wrapping_add(((blocksize - i) as u16).wrapping_mul(byte.into()));
            }
            let sum = [(a >> 8) as u8, a as u8, (b >> 8) as u8, b as u8];
            file.extend_from_slice(&sum[4 - weak..]);
            file.extend_from_slice(&Md4::digest(&block)[..strong]);
        }
        file
    }

    struct Folder(PathBuf);

    impl Folder {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydra-zsync-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn part(&self) -> PathBuf {
            self.0.join("update.part")
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct Server {
        url: String,
        sent: Arc<AtomicUsize>,
        limit: Arc<AtomicUsize>,
        ranges: Arc<Mutex<usize>>,
    }

    fn serve(body: Vec<u8>, honours_ranges: bool) -> Server {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file", listener.local_addr().unwrap());
        let sent = Arc::new(AtomicUsize::new(0));
        let limit = Arc::new(AtomicUsize::new(usize::MAX));
        let ranges = Arc::new(Mutex::new(0));
        let (count, cut, seen) = (sent.clone(), limit.clone(), ranges.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut range = None;
                let mut line = String::new();
                while reader.read_line(&mut line).unwrap_or(0) > 2 {
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("range: bytes=") {
                        let (from, to) = value.trim().split_once('-').unwrap();
                        range = Some((
                            from.parse::<usize>().unwrap(),
                            to.parse::<usize>().unwrap() + 1,
                        ));
                    }
                    line.clear();
                }
                *seen.lock().unwrap() += 1;
                let (status, rest) = match range {
                    Some((from, to)) if honours_ranges => {
                        ("206 Partial Content", &body[from..to.min(body.len())])
                    }
                    _ => ("200 OK", &body[..]),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                );
                let some = rest.len().min(cut.swap(usize::MAX, Ordering::SeqCst));
                count.fetch_add(some, Ordering::SeqCst);
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&rest[..some]);
            }
        });
        Server {
            url,
            sent,
            limit,
            ranges,
        }
    }

    fn sum(bytes: &[u8]) -> String {
        format!("{:x}", Sha256::digest(bytes))
    }

    fn update(
        server: &Server,
        folder: &Folder,
        old: &[u8],
        new: &[u8],
        control: Control,
    ) -> Result<Fetched, FetchError> {
        let index = Index::parse(&make(new, 2048, 2, 2, 5)).unwrap();
        let work = index.survey(old, &folder.part());
        fetch(
            &Client::new(),
            &index,
            &work,
            old,
            &Want {
                url: &server.url,
                size: new.len() as u64,
                sha256: &sum(new),
            },
            &folder.part(),
            &mut |_, _| control,
        )
    }

    fn changed() -> (Vec<u8>, Vec<u8>) {
        let old = noise(1_000_000, 7);
        let mut new = old.clone();
        new.splice(500_000..500_100, noise(3000, 9));
        (old, new)
    }

    #[test]
    fn the_test_maker_writes_blocks_as_zsyncmake_does() {
        let golden = golden();
        let made = make(&golden_data(), 2048, 2, 2, 3);
        assert_eq!(made[made.len() - 50..], golden[golden.len() - 50..]);
    }

    #[test]
    fn a_file_from_zsyncmake_is_read() {
        let index = Index::parse(&golden()).unwrap();
        assert_eq!(index.length, 20000);
        let data = golden_data();
        let found = index.find(&data);
        assert_eq!(found.len(), 10);
        assert!(found.iter().all(Option::is_some), "{found:?}");
        assert!(index.find(&noise(20000, 3)).iter().all(Option::is_none));
    }

    #[test]
    fn what_is_not_an_index_is_refused() {
        assert!(Index::parse(b"").is_none());
        assert!(Index::parse(b"<html>not found</html>").is_none());
        let mut short = golden();
        short.pop();
        assert!(Index::parse(&short).is_none());
        assert!(
            Index::parse(b"zsync: 0.6.2\nBlocksize: 0\nLength: 5\nHash-Lengths: 1,2,3\n\n")
                .is_none()
        );
    }

    #[test]
    fn a_seed_with_little_in_common_is_searched_quickly() {
        let new = noise(8_000_000, 21);
        let index = Index::parse(&make(&new, 2048, 2, 2, 5)).unwrap();
        let old = noise(12_000_000, 22);
        let quickest = |run: &dyn Fn()| {
            (0..3)
                .map(|_| {
                    let start = std::time::Instant::now();
                    run();
                    start.elapsed()
                })
                .min()
                .unwrap()
        };
        let one_pass = quickest(&|| {
            let mut sum = Rolling::of(&old[..2048]);
            for at in 1..=old.len() - 2048 {
                sum.roll(old[at - 1], old[at + 2047], 2048);
                std::hint::black_box(sum.value());
            }
        });
        let search = quickest(&|| assert!(index.find(&old).iter().all(Option::is_none)));
        assert!(search < one_pass * 10, "{search:?}, one pass {one_pass:?}");
    }

    #[test]
    fn only_what_changed_is_downloaded() {
        let (old, new) = changed();
        let server = serve(new.clone(), true);
        let folder = Folder::new();
        assert_eq!(
            update(&server, &folder, &old, &new, Control::Go),
            Ok(Fetched::Done)
        );
        assert_eq!(std::fs::read(folder.part()).unwrap(), new);
        let sent = server.sent.load(Ordering::SeqCst);
        assert!(sent < 20_000, "{sent}");
    }

    #[test]
    fn a_server_without_ranges_still_gives_the_file() {
        let (old, new) = changed();
        let server = serve(new.clone(), false);
        let folder = Folder::new();
        assert_eq!(
            update(&server, &folder, &old, &new, Control::Go),
            Ok(Fetched::Done)
        );
        assert_eq!(std::fs::read(folder.part()).unwrap(), new);
    }

    #[test]
    fn a_dropped_connection_resumes_from_what_arrived() {
        let old = noise(200_000, 1);
        let new = noise(200_000, 2);
        let server = serve(new.clone(), true);
        let folder = Folder::new();
        server.limit.store(150_000, Ordering::SeqCst);
        let first = update(&server, &folder, &old, &new, Control::Go);
        assert!(matches!(first, Err(FetchError::Connection(_))), "{first:?}");
        let index = Index::parse(&make(&new, 2048, 2, 2, 5)).unwrap();
        let work = index.survey(&old, &folder.part());
        assert_eq!(work.total, 200_000);
        assert!(work.saved() > 140_000, "{}", work.saved());
        assert_eq!(
            update(&server, &folder, &old, &new, Control::Go),
            Ok(Fetched::Done)
        );
        assert_eq!(std::fs::read(folder.part()).unwrap(), new);
        assert!(server.sent.load(Ordering::SeqCst) < 210_000);
    }

    #[test]
    fn pause_keeps_the_part_and_cancel_removes_it() {
        let (old, new) = changed();
        let server = serve(new.clone(), true);
        let folder = Folder::new();
        assert_eq!(
            update(&server, &folder, &old, &new, Control::Pause),
            Ok(Fetched::Paused)
        );
        assert!(folder.part().exists());
        assert_eq!(
            update(&server, &folder, &old, &new, Control::Cancel),
            Ok(Fetched::Cancelled)
        );
        assert!(!folder.part().exists());
    }

    #[test]
    fn a_wrong_checksum_deletes_the_file() {
        let (old, new) = changed();
        let server = serve(new.clone(), true);
        let folder = Folder::new();
        let index = Index::parse(&make(&new, 2048, 2, 2, 5)).unwrap();
        let work = index.survey(&old, &folder.part());
        let got = fetch(
            &Client::new(),
            &index,
            &work,
            &old,
            &Want {
                url: &server.url,
                size: new.len() as u64,
                sha256: &sum(b"other"),
            },
            &folder.part(),
            &mut |_, _| Control::Go,
        );
        assert_eq!(got, Err(FetchError::Mismatch));
        assert!(!folder.part().exists());
        assert!(*server.ranges.lock().unwrap() > 0);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn any_edit_of_the_old_file_becomes_the_new_one(
            size in 1usize..40_000,
            at in 0.0f64..1.0,
            removed in 0usize..5000,
            added in 0usize..5000,
            zeros in any::<bool>(),
        ) {
            let mut old = noise(size, 11);
            if zeros {
                old[size / 4..size / 2].fill(0);
            }
            let start = (size as f64 * at) as usize;
            let mut new = old.clone();
            new.splice(start..(start + removed).min(size), noise(added, 13));
            prop_assume!(!new.is_empty());
            let server = serve(new.clone(), true);
            let folder = Folder::new();
            prop_assert_eq!(update(&server, &folder, &old, &new, Control::Go), Ok(Fetched::Done));
            prop_assert_eq!(std::fs::read(folder.part()).unwrap(), new);
        }
    }
}

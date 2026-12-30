use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use super::handover::set_ready;
use crate::files::{copy_tree, flush};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub tree: String,
    pub sha256: String,
    pub size: u64,
}

impl Part {
    pub fn asset(&self, label: &str) -> String {
        format!("hydraplus-{label}-part-{}.tar.zst", self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssembleError {
    Disk(String),
    Mismatch(String),
}

fn disk(error: std::io::Error) -> AssembleError {
    AssembleError::Disk(error.to_string())
}

pub fn parse_manifest(list: &str) -> Vec<Part> {
    list.lines()
        .filter_map(|line| {
            let mut fields = line.splitn(4, ' ');
            let tree = fields.next()?.to_string();
            let sha256 = fields.next()?.to_string();
            let size = fields.next()?.parse().ok()?;
            let name = fields.next()?.to_string();
            let inside = !matches!(name.as_str(), "" | "." | "..") && !name.contains('/');
            inside.then_some(Part {
                name,
                tree,
                sha256,
                size,
            })
        })
        .collect()
}

fn walk(base: &Path, path: &Path, found: &mut Vec<PathBuf>) -> std::io::Result<()> {
    if std::fs::symlink_metadata(base.join(path))?.is_dir() {
        for entry in std::fs::read_dir(base.join(path))? {
            walk(base, &path.join(entry?.file_name()), found)?;
        }
    } else {
        found.push(path.to_path_buf());
    }
    Ok(())
}

fn hash_tree(base: &Path, name: &str) -> std::io::Result<String> {
    let mut found = Vec::new();
    walk(base, Path::new(name), &mut found)?;
    found.sort_by(|a, b| a.as_os_str().as_bytes().cmp(b.as_os_str().as_bytes()));
    let mut all = Sha256::new();
    for path in found {
        let full = base.join(&path);
        let meta = std::fs::symlink_metadata(&full)?;
        let (kind, detail): (&[u8], Vec<u8>) = if meta.is_symlink() {
            (
                b"l",
                std::fs::read_link(&full)?.as_os_str().as_bytes().to_vec(),
            )
        } else {
            let mut file = Sha256::new();
            std::io::copy(&mut std::fs::File::open(&full)?, &mut file)?;
            let bit = if meta.permissions().mode() & 0o111 != 0 {
                "x"
            } else {
                "-"
            };
            (b"f", format!("{bit}{:x}", file.finalize()).into_bytes())
        };
        for field in [kind, path.as_os_str().as_bytes(), &detail] {
            all.update(field);
            all.update([0]);
        }
    }
    Ok(format!("{:x}", all.finalize()))
}

pub fn tree_hash(base: &Path, name: &str) -> Option<String> {
    hash_tree(base, name).ok()
}

pub fn changed<'a>(parts: &'a [Part], current: &Path) -> Vec<&'a Part> {
    parts
        .iter()
        .filter(|part| tree_hash(current, &part.name).as_ref() != Some(&part.tree))
        .collect()
}

fn unpack(archive: &Path, into: &Path) -> Result<(), AssembleError> {
    let status = Command::new("tar")
        .arg("--zstd")
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(into)
        .status()
        .map_err(disk)?;
    if status.success() {
        Ok(())
    } else {
        Err(AssembleError::Disk(format!(
            "tar could not unpack {}",
            archive.display()
        )))
    }
}

fn fill(
    parts: &[Part],
    current: &Path,
    downloads: &Path,
    staging: &Path,
) -> Result<(), AssembleError> {
    for part in parts {
        let download = downloads.join(&part.name);
        if download.exists() {
            unpack(&download, staging)?;
        } else {
            copy_tree(&current.join(&part.name), &staging.join(&part.name)).map_err(disk)?;
        }
        if tree_hash(staging, &part.name).as_ref() != Some(&part.tree) {
            return Err(AssembleError::Mismatch(part.name.clone()));
        }
    }
    flush(staging)
        .and_then(|()| set_ready(staging))
        .map_err(disk)
}

pub fn assemble(
    parts: &[Part],
    current: &Path,
    downloads: &Path,
    folder: &Path,
) -> Result<(), AssembleError> {
    let (Some(root), Some(name)) = (folder.parent(), folder.file_name()) else {
        return Err(AssembleError::Disk("no folder for the new version".into()));
    };
    let mut staging_name = std::ffi::OsString::from("staging-");
    staging_name.push(name);
    let staging = root.join(staging_name);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(disk)?;
    let done = fill(parts, current, downloads, &staging).and_then(|()| {
        let _ = std::fs::remove_dir_all(folder);
        std::fs::rename(&staging, folder).map_err(disk)
    });
    if done.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydra-parts-{}-{}",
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

    fn write(base: &Path, path: &str, body: &[u8], mode: u32) {
        let file = base.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, body).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn app(base: &Path, program: &[u8]) {
        write(base, "hydraplus", program, 0o755);
        write(base, "lib/libx.so.1.2", b"library", 0o644);
        symlink("libx.so.1.2", base.join("lib/libx.so.1")).unwrap();
        write(base, "legendary/python/a b.py", b"print()", 0o644);
    }

    fn pack(payload: &Path, out: &Path) -> Vec<Part> {
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/package/make-parts.py");
        let status = Command::new("python3")
            .arg("-I")
            .arg(script)
            .arg(payload)
            .arg(out)
            .arg("v1.0.3")
            .status()
            .unwrap();
        assert!(status.success());
        parse_manifest(&std::fs::read_to_string(out.join("hydraplus-v1.0.3-parts.txt")).unwrap())
    }

    #[test]
    fn a_tree_hash_follows_content_modes_links_and_names() {
        let scratch = Scratch::new();
        let base = &scratch.0;
        app(base, b"one");
        let lib = tree_hash(base, "lib").unwrap();
        assert_eq!(tree_hash(base, "lib"), Some(lib.clone()));
        write(base, "lib/libx.so.1.2", b"library", 0o755);
        let executable = tree_hash(base, "lib").unwrap();
        assert_ne!(executable, lib);
        write(base, "lib/libx.so.1.2", b"changed", 0o755);
        assert_ne!(tree_hash(base, "lib").unwrap(), executable);
        write(base, "lib/libx.so.1.2", b"library", 0o644);
        assert_eq!(tree_hash(base, "lib"), Some(lib.clone()));
        std::fs::remove_file(base.join("lib/libx.so.1")).unwrap();
        symlink("other", base.join("lib/libx.so.1")).unwrap();
        assert_ne!(tree_hash(base, "lib").unwrap(), lib);
        assert_eq!(tree_hash(base, "missing"), None);
    }

    #[test]
    fn the_packaging_script_lists_every_item_as_the_app_hashes_it() {
        let scratch = Scratch::new();
        let (payload, out) = (scratch.0.join("payload"), scratch.0.join("out"));
        app(&payload, b"one");
        std::fs::create_dir_all(&out).unwrap();
        let parts = pack(&payload, &out);
        let names: Vec<&str> = parts.iter().map(|part| part.name.as_str()).collect();
        assert_eq!(names, ["hydraplus", "legendary", "lib"]);
        for part in &parts {
            assert_eq!(
                Some(&part.tree),
                tree_hash(&payload, &part.name).as_ref(),
                "{}",
                part.name
            );
            let asset = out.join(part.asset("v1.0.3"));
            assert_eq!(std::fs::metadata(&asset).unwrap().len(), part.size);
            assert!(crate::self_update::fetch::matches(&asset, &part.sha256));
        }
    }

    #[test]
    fn only_changed_items_are_wanted_and_the_result_matches_the_new_build() {
        let scratch = Scratch::new();
        let (old, new, out) = (
            scratch.0.join("old"),
            scratch.0.join("new"),
            scratch.0.join("out"),
        );
        app(&old, b"one");
        app(&new, b"two");
        std::fs::create_dir_all(&out).unwrap();
        let parts = pack(&new, &out);
        let wanted = changed(&parts, &old);
        assert_eq!(
            wanted.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["hydraplus"]
        );
        let downloads = scratch.0.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        for part in &wanted {
            std::fs::copy(out.join(part.asset("v1.0.3")), downloads.join(&part.name)).unwrap();
        }
        let folder = scratch.0.join("app/v1.0.3");
        assemble(&parts, &old, &downloads, &folder).unwrap();
        for part in &parts {
            assert_eq!(
                tree_hash(&folder, &part.name),
                Some(part.tree.clone()),
                "{}",
                part.name
            );
        }
        assert!(folder.join("ready").exists());
    }

    #[test]
    fn an_item_that_does_not_match_leaves_no_new_version() {
        let scratch = Scratch::new();
        let (old, out) = (scratch.0.join("old"), scratch.0.join("out"));
        app(&old, b"one");
        std::fs::create_dir_all(&out).unwrap();
        let mut parts = pack(&old, &out);
        parts[0].tree = "0".repeat(64);
        let folder = scratch.0.join("app/v1.0.3");
        let downloads = scratch.0.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        std::fs::copy(
            out.join(parts[0].asset("v1.0.3")),
            downloads.join("hydraplus"),
        )
        .unwrap();
        assert!(matches!(
            assemble(&parts, &old, &downloads, &folder),
            Err(AssembleError::Mismatch(name)) if name == "hydraplus"
        ));
        assert!(!folder.exists());
        assert_eq!(std::fs::read_dir(scratch.0.join("app")).unwrap().count(), 0);
    }

    #[test]
    fn names_that_leave_the_folder_are_not_listed() {
        let hash = "a".repeat(64);
        let list = format!(
            "{hash} {hash} 3 ..\n{hash} {hash} 3 a/b\n{hash} {hash} 3 .\n{hash} {hash} 3 ok\n"
        );
        let parts = parse_manifest(&list);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].name, "ok");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn any_content_change_changes_the_hash(a in any::<Vec<u8>>(), b in any::<Vec<u8>>()) {
            let scratch = Scratch::new();
            write(&scratch.0, "item", &a, 0o644);
            let first = tree_hash(&scratch.0, "item");
            write(&scratch.0, "item", &b, 0o644);
            prop_assert_eq!(first == tree_hash(&scratch.0, "item"), a == b);
        }
    }
}

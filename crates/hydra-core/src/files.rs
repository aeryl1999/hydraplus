use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.components().collect::<PathBuf>().into_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let partial = beside(path, ".partial");
    let written = File::create(&partial)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&partial, path));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

#[cfg(target_os = "linux")]
pub fn flush(path: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let open = File::open(path)?;
    if unsafe { libc::syncfs(open.as_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
pub fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if meta.is_symlink() {
        return std::os::unix::fs::symlink(fs::read_link(from)?, to);
    }
    if meta.is_file() {
        if fs::copy(from, to)? != meta.len() {
            return Err(io::Error::other(format!(
                "{} changed while it was copied",
                from.display()
            )));
        }
        return Ok(());
    }
    if !meta.is_dir() {
        return Ok(());
    }
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        copy_tree(&entry.path(), &to.join(entry.file_name()))?;
    }
    fs::set_permissions(to, meta.permissions())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn folder() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hydra-files-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    proptest! {
        #[test]
        fn beside_never_lands_inside_the_folder(name in "[a-z]{1,8}", slashes in 0usize..3) {
            let path = PathBuf::from(format!("/data/{name}{}", "/".repeat(slashes)));
            let expected = std::ffi::OsString::from(format!("/data/{name}.old"));
            prop_assert_eq!(beside(&path, ".old").into_os_string(), expected);
        }

        #[test]
        fn a_write_leaves_exactly_the_new_contents(
            old in prop::collection::vec(any::<u8>(), 0..64),
            new in prop::collection::vec(any::<u8>(), 0..64),
        ) {
            let dir = folder();
            let path = dir.join("inside/state.json");
            write_atomic(&path, &old).unwrap();
            write_atomic(&path, &new).unwrap();
            prop_assert_eq!(fs::read(&path).unwrap(), new);
            prop_assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn a_write_that_fails_leaves_the_old_file_and_no_partial() {
        let dir = folder();
        fs::create_dir(dir.join("taken")).unwrap();
        assert!(write_atomic(&dir.join("taken"), b"x").is_err());
        assert!(dir.join("taken").is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_copied_tree_keeps_links_contents_and_permissions() {
        let dir = folder();
        let from = dir.join("from");
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("sub/run"), "x").unwrap();
        fs::set_permissions(from.join("sub/run"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(from.join("sub"), fs::Permissions::from_mode(0o750)).unwrap();
        symlink("missing", from.join("link")).unwrap();
        let to = dir.join("to");
        copy_tree(&from, &to).unwrap();
        flush(&to).unwrap();
        let mode = |path: &str| fs::metadata(to.join(path)).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode("sub"), mode("sub/run")), (0o750, 0o755));
        assert_eq!(
            fs::read_link(to.join("link")).unwrap(),
            Path::new("missing")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::Duration;

use super::BuildLabel;

pub const EXECUTABLE: &str = "hydraplus";
pub const STARTED_ENV: &str = "HYDRAPLUS_STARTED";
pub const PACKAGED_ENV: &str = "HYDRAPLUS_PACKAGED_EXE";
const READY: &str = "ready";
const STARTED: &str = "started";
const FAILED: &str = "failed";
const POLL: Duration = Duration::from_millis(50);
const TEXT_FILE_BUSY: i32 = 26;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Exit(i32),
}

fn versions(root: &Path) -> Vec<(BuildLabel, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let label = BuildLabel::parse(entry.file_name().to_str()?)?;
            Some((label, entry.path()))
        })
        .collect()
}

pub fn set_ready(folder: &Path) -> std::io::Result<()> {
    std::fs::write(folder.join(READY), "")
}

pub fn choose(root: &Path, installed: BuildLabel) -> Option<PathBuf> {
    versions(root)
        .into_iter()
        .filter(|(label, folder)| {
            *label > installed && folder.join(READY).exists() && !folder.join(FAILED).exists()
        })
        .max_by_key(|(label, _)| *label)
        .map(|(_, folder)| folder)
}

pub fn failed(root: &Path) -> Option<BuildLabel> {
    versions(root)
        .into_iter()
        .filter(|(_, folder)| folder.join(FAILED).exists())
        .map(|(label, _)| label)
        .max()
}

pub fn prune(root: &Path, running: BuildLabel) {
    for (label, folder) in versions(root) {
        if label < running
            && let Err(error) = std::fs::remove_dir_all(&folder)
        {
            log::warn!("could not remove {}: {error}", folder.display());
        }
    }
}

fn spawn(command: &mut Command) -> std::io::Result<Child> {
    for _ in 0..20 {
        match command.spawn() {
            Err(error) if error.raw_os_error() == Some(TEXT_FILE_BUSY) => std::thread::sleep(POLL),
            result => return result,
        }
    }
    command.spawn()
}

fn watch(folder: &Path, packaged: &Path, args: &[OsString]) -> std::io::Result<Outcome> {
    let started = folder.join(STARTED);
    let _ = std::fs::remove_file(&started);
    let mut child = spawn(
        Command::new(folder.join(EXECUTABLE))
            .args(args)
            .env(STARTED_ENV, &started)
            .env(PACKAGED_ENV, packaged),
    )?;
    loop {
        if let Some(status) = child.try_wait()? {
            let opened = started.exists() || status.success();
            return Ok(if opened {
                Outcome::Exit(status.code().unwrap_or(1))
            } else {
                Outcome::Stay
            });
        }
        if started.exists() {
            return Ok(Outcome::Exit(child.wait()?.code().unwrap_or(1)));
        }
        std::thread::sleep(POLL);
    }
}

pub fn hand_over(
    root: &Path,
    installed: BuildLabel,
    packaged: &Path,
    args: &[OsString],
) -> Outcome {
    let Some(folder) = choose(root, installed) else {
        return Outcome::Stay;
    };
    let outcome = watch(&folder, packaged, args).unwrap_or_else(|error| {
        log::error!("could not start {}: {error}", folder.display());
        Outcome::Stay
    });
    if outcome == Outcome::Stay
        && let Err(error) = std::fs::write(folder.join(FAILED), "")
    {
        log::error!("could not mark {} as failed: {error}", folder.display());
    }
    outcome
}

pub fn mark_started() {
    if let Some(path) = std::env::var_os(STARTED_ENV)
        && let Err(error) = std::fs::write(&path, "")
    {
        log::warn!("could not mark the start: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct Root(PathBuf);

    impl Root {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "hydra-handover-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn add(&self, label: &str, script: &str) -> PathBuf {
            let folder = self.0.join(label);
            std::fs::create_dir_all(&folder).unwrap();
            let exe = folder.join(EXECUTABLE);
            std::fs::write(&exe, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            set_ready(&folder).unwrap();
            folder
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn label(text: &str) -> BuildLabel {
        BuildLabel::parse(text).unwrap()
    }

    fn start(root: &Root, installed: &str) -> Outcome {
        hand_over(
            &root.0,
            label(installed),
            Path::new("/opt/hydraplus/hydraplus"),
            &[],
        )
    }

    #[test]
    fn the_newest_ready_version_above_the_installed_one_is_chosen() {
        let root = Root::new();
        root.add("v1.0.2", "");
        let newest = root.add("v1.0.3", "");
        let unfinished = root.add("v1.0.4", "");
        std::fs::remove_file(unfinished.join(READY)).unwrap();
        std::fs::create_dir_all(root.0.join("notes")).unwrap();
        assert_eq!(choose(&root.0, label("v1.0.1")), Some(newest));
        assert_eq!(choose(&root.0, label("v1.0.3")), None);
        assert_eq!(choose(&root.0, label("v1.1.0")), None);
        assert_eq!(choose(&root.0.join("missing"), label("v1.0.1")), None);
    }

    #[test]
    fn a_version_that_opens_is_followed_to_its_end() {
        let root = Root::new();
        let folder = root.add(
            "v1.0.2",
            "touch \"$HYDRAPLUS_STARTED\"; echo \"$HYDRAPLUS_PACKAGED_EXE $1\" > \"$(dirname \"$0\")/seen\"; exit 3",
        );
        let got = hand_over(
            &root.0,
            label("v1.0.1"),
            Path::new("/opt/hydraplus/hydraplus"),
            &["hydraplus://x".into()],
        );
        assert_eq!(got, Outcome::Exit(3));
        assert_eq!(
            std::fs::read_to_string(folder.join("seen")).unwrap(),
            "/opt/hydraplus/hydraplus hydraplus://x\n"
        );
        assert_eq!(failed(&root.0), None);
    }

    #[test]
    fn a_version_that_crashes_before_opening_is_not_tried_again() {
        let root = Root::new();
        let folder = root.add("v1.0.2", "echo run >> \"$(dirname \"$0\")/runs\"; exit 1");
        assert_eq!(start(&root, "v1.0.1"), Outcome::Stay);
        assert_eq!(start(&root, "v1.0.1"), Outcome::Stay);
        assert_eq!(
            std::fs::read_to_string(folder.join("runs")).unwrap(),
            "run\n"
        );
        assert_eq!(failed(&root.0), Some(label("v1.0.2")));
    }

    #[test]
    fn a_clean_exit_before_opening_is_not_a_failure() {
        let root = Root::new();
        root.add("v1.0.2", "exit 0");
        assert_eq!(start(&root, "v1.0.1"), Outcome::Exit(0));
        assert_eq!(failed(&root.0), None);
    }

    #[test]
    fn an_old_started_marker_does_not_hide_a_crash() {
        let root = Root::new();
        let folder = root.add("v1.0.2", "exit 1");
        std::fs::write(folder.join(STARTED), "").unwrap();
        assert_eq!(start(&root, "v1.0.1"), Outcome::Stay);
        assert_eq!(failed(&root.0), Some(label("v1.0.2")));
    }

    #[test]
    fn a_program_that_cannot_run_is_not_tried_again() {
        let root = Root::new();
        let folder = root.add("v1.0.2", "");
        std::fs::remove_file(folder.join(EXECUTABLE)).unwrap();
        std::fs::write(folder.join(EXECUTABLE), "not a program").unwrap();
        assert_eq!(start(&root, "v1.0.1"), Outcome::Stay);
        assert_eq!(failed(&root.0), Some(label("v1.0.2")));
    }

    #[test]
    fn versions_older_than_the_running_one_are_removed() {
        let root = Root::new();
        let old = root.add("v1.0.1", "");
        let running = root.add("v1.0.3", "");
        let older = root.add("v1.0.2", "");
        let newer = root.add("v1.0.4", "");
        std::fs::create_dir_all(root.0.join("notes")).unwrap();
        prune(&root.0, label("v1.0.3"));
        assert!(running.exists() && newer.exists());
        assert!(!old.exists() && !older.exists());
        assert!(root.0.join("notes").exists());
    }
}

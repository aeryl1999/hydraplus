use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::App;
use hydra_core::self_update::fetch::{Control, Fetched};
use hydra_core::self_update::handover::{self, Outcome};
use hydra_core::self_update::updater::{self, Found, Plan, UpdateError};
use hydra_core::self_update::{self, BuildLabel, InstallKind, Release};
use serde_json::{Map, Value};

use crate::app::{tr, tr_with_string};
use crate::services::{notify, prefs, quit};
use crate::ui_thread;

pub const CHECK_PREF: &str = "hydraplusCheckForUpdates";
const UPDATES_URL: &str = "https://api.github.com/repos/aeryl1999/hydraplus-updates/releases";
const HISTORY_URL: &str = "https://api.github.com/repos/aeryl1999/hydraplus/releases";
const NOTIFIED_KEY: &str = "update-notified";
const DAY: u64 = 86_400;
const RETRY_SECONDS: u64 = 8;
const REPAINT: Duration = Duration::from_millis(250);

const GO: u8 = 0;
const PAUSE: u8 = 1;
const CANCEL: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    Unreachable,
    UpToDate,
    Available,
    Downloading,
    Verifying,
    Paused,
    Waiting,
    Ready,
    Mismatch,
    Failed,
    DidNotStart,
    NeedsPackage,
}

#[derive(Debug, Clone, Default)]
pub struct View {
    pub status: Status,
    pub latest: Option<BuildLabel>,
    pub done: u64,
    pub total: u64,
    pub speed: u64,
    pub retry_in: u64,
    pub checked_at: Option<u64>,
    pub releases: Arc<Vec<Release>>,
}

static STATE: LazyLock<Mutex<View>> = LazyLock::new(Mutex::default);
static CONTROL: AtomicU8 = AtomicU8::new(GO);
static BUSY: AtomicBool = AtomicBool::new(false);
static RETRY: AtomicBool = AtomicBool::new(false);

pub fn view() -> View {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn repaint() {
    ui_thread::invoke(|cx| cx.refresh_windows());
}

fn change(edit: impl FnOnce(&mut View)) {
    edit(&mut STATE.lock().unwrap_or_else(|e| e.into_inner()));
    repaint();
}

fn status(status: Status) {
    change(|view| view.status = status);
}

fn needs_attention(status: Status) -> bool {
    !matches!(
        status,
        Status::Idle | Status::Checking | Status::Unreachable | Status::UpToDate
    )
}

pub fn has_update() -> bool {
    needs_attention(view().status)
}

pub fn checking_enabled() -> bool {
    prefs::get()
        .get(CHECK_PREF)
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

pub fn set_checking(on: bool, cx: &mut App) {
    let mut patch = Map::new();
    patch.insert(CHECK_PREF.into(), Value::Bool(on));
    prefs::update(patch, cx);
    if on {
        check();
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

pub fn hand_over() {
    if !matches!(
        self_update::current_install(),
        InstallKind::Arch | InstallKind::Deb | InstallKind::Flatpak
    ) {
        return;
    }
    let (Some(root), Ok(packaged)) = (self_update::root(), std::env::current_exe()) else {
        return;
    };
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Outcome::Exit(code) =
        handover::hand_over(&root, self_update::installed_label(), &packaged, &args)
    {
        std::process::exit(code);
    }
}

pub fn started() {
    handover::mark_started();
    let spawned = std::thread::Builder::new()
        .name("update-check".into())
        .spawn(|| {
            if let Some(root) = self_update::root() {
                handover::prune(&root, self_update::installed_label());
            }
            loop {
                let due = view()
                    .checked_at
                    .is_none_or(|at| now().saturating_sub(at) >= DAY);
                if due {
                    ui_thread::invoke(|_| {
                        if checking_enabled() {
                            check();
                        }
                    });
                }
                std::thread::sleep(Duration::from_secs(60 * 60));
            }
        });
    if let Err(error) = spawned {
        log::warn!(target: "updates", "update checks did not start: {error}");
    }
}

fn worker(job: impl FnOnce(&reqwest::blocking::Client) + Send + 'static) {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("update".into())
        .spawn(move || {
            hydra_cloud_save::lower_priority();
            let client = reqwest::blocking::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .build();
            match client {
                Ok(client) => job(&client),
                Err(error) => log::error!(target: "updates", "no HTTP client: {error}"),
            }
            BUSY.store(false, Ordering::SeqCst);
            repaint();
        });
    if let Err(error) = spawned {
        BUSY.store(false, Ordering::SeqCst);
        log::warn!(target: "updates", "update did not start: {error}");
    }
}

fn releases_url(url: &str) -> String {
    std::env::var("HYDRAPLUS_RELEASES_URL")
        .ok()
        .filter(|_| cfg!(debug_assertions))
        .unwrap_or_else(|| url.into())
}

fn running_folder() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(std::path::Path::to_path_buf)
}

fn plan(
    client: &reqwest::blocking::Client,
    release: &Release,
) -> Result<(Plan, std::path::PathBuf, std::path::PathBuf), UpdateError> {
    let appimage = self_update::appimage();
    let current = appimage.clone().or_else(running_folder);
    let (Some(current), Some(root)) = (current, self_update::root()) else {
        return Err(UpdateError::Disk("no folder for updates".into()));
    };
    let plan = if appimage.is_some() {
        updater::plan_appimage(client, release, &current, &root)?
    } else {
        updater::plan(client, release, &current, &root)?
    };
    Ok((plan, current, root))
}

fn failure(error: &UpdateError) -> Status {
    log::warn!(target: "updates", "update: {error:?}");
    match error {
        UpdateError::Connection(_) => Status::Unreachable,
        UpdateError::Disk(_) => Status::Failed,
        UpdateError::Mismatch => Status::Mismatch,
        UpdateError::NeedsPackage => Status::NeedsPackage,
    }
}

pub fn check() {
    worker(|client| {
        status(Status::Checking);
        change(|view| view.checked_at = Some(now()));
        let updates = match updater::releases(client, &releases_url(UPDATES_URL)) {
            Ok(updates) => updates,
            Err(error) => return status(failure(&error)),
        };
        let history =
            updater::releases(client, &releases_url(HISTORY_URL)).unwrap_or_else(|error| {
                log::warn!(target: "updates", "older releases: {error:?}");
                Vec::new()
            });
        let releases = Arc::new(self_update::with_history(updates, history));
        change(|view| view.releases = releases.clone());
        let Some(root) = self_update::root() else {
            return status(Status::UpToDate);
        };
        let installed = self_update::installed_label();
        let (found, label) = match updater::settle(&releases, installed, &root) {
            Found::UpToDate => return status(Status::UpToDate),
            Found::Ready(label) => (Status::Ready, label),
            Found::DidNotStart(label) => (Status::DidNotStart, label),
            Found::Available(label) => (Status::Available, label),
            Found::Paused(label) => (Status::Paused, label),
        };
        change(|view| view.latest = Some(label));
        let mut found = found;
        if matches!(found, Status::Available | Status::Paused)
            && let Some(release) = self_update::newer_release(&releases, installed)
        {
            match plan(client, release) {
                Ok((plan, _, root)) => {
                    if plan.applied() {
                        found = Status::Ready;
                    }
                    change(|view| {
                        view.total = plan.total();
                        view.done = plan.saved(&root);
                    });
                }
                Err(error) => found = failure(&error),
            }
        }
        status(found);
        if matches!(found, Status::Available | Status::NeedsPackage) {
            announce(label);
        }
    });
}

fn announce(label: BuildLabel) {
    ui_thread::invoke(move |_| {
        let last = crate::app::storage_get(NOTIFIED_KEY).and_then(|at| at.parse().ok());
        if !checking_enabled() || !self_update::should_notify(last, now()) {
            return;
        }
        crate::app::storage_set(NOTIFIED_KEY, &now().to_string());
        let title = tr_with_string(
            "updates.available",
            &[("version", label.to_string().as_str().into())],
        );
        notify::show_clickable_async(
            format!("Hydra+ {title}"),
            tr("updates.notification_body").to_string(),
            None,
            || {
                ui_thread::invoke(|cx| {
                    crate::shell::navigate(String::from("/settings?tab=about"), cx)
                })
            },
        );
    });
}

pub fn download() {
    CONTROL.store(GO, Ordering::SeqCst);
    worker(|client| {
        let installed = self_update::installed_label();
        let releases = view().releases;
        let Some(release) = self_update::newer_release(&releases, installed) else {
            return status(Status::UpToDate);
        };
        if let Some(root) = self_update::root()
            && updater::settle(&releases, installed, &root) == Found::DidNotStart(release.label)
        {
            updater::forget(&root, release.label);
        }
        status(Status::Downloading);
        loop {
            match attempt(client, release) {
                Ok(Fetched::Done) => return status(Status::Ready),
                Ok(Fetched::Paused) => return status(Status::Paused),
                Ok(Fetched::Cancelled) => {
                    change(|view| view.done = 0);
                    return status(Status::Available);
                }
                Err(UpdateError::Connection(error)) => {
                    log::warn!(target: "updates", "download: {error}");
                    match wait() {
                        CANCEL => {
                            if let Some(root) = self_update::root() {
                                updater::discard(&root);
                            }
                            change(|view| view.done = 0);
                            return status(Status::Available);
                        }
                        PAUSE => {
                            if let Some(root) = self_update::root()
                                && let Err(error) = updater::pause(&root, release.label)
                            {
                                log::warn!(target: "updates", "pause: {error:?}");
                            }
                            return status(Status::Paused);
                        }
                        _ => status(Status::Downloading),
                    }
                }
                Err(error) => return status(failure(&error)),
            }
        }
    });
}

fn attempt(client: &reqwest::blocking::Client, release: &Release) -> Result<Fetched, UpdateError> {
    let (plan, current, root) = plan(client, release)?;
    let mut mark = (Instant::now(), plan.saved(&root));
    let mut painted = Instant::now() - REPAINT;
    updater::run(client, &plan, &current, &root, &mut |done, total| {
        let elapsed = mark.0.elapsed();
        let speed = (elapsed >= Duration::from_secs(1)).then(|| {
            let speed = done.saturating_sub(mark.1) as f64 / elapsed.as_secs_f64();
            mark = (Instant::now(), done);
            speed as u64
        });
        if painted.elapsed() >= REPAINT || done == total {
            painted = Instant::now();
            change(|view| {
                view.done = done;
                view.total = total;
                view.speed = speed.unwrap_or(view.speed);
                if done == total {
                    view.status = Status::Verifying;
                }
            });
        }
        match CONTROL.load(Ordering::SeqCst) {
            PAUSE => Control::Pause,
            CANCEL => Control::Cancel,
            _ => Control::Go,
        }
    })
}

fn wait() -> u8 {
    RETRY.store(false, Ordering::SeqCst);
    for left in (1..=RETRY_SECONDS).rev() {
        change(|view| {
            view.status = Status::Waiting;
            view.retry_in = left;
            view.speed = 0;
        });
        for _ in 0..10 {
            let control = CONTROL.load(Ordering::SeqCst);
            if control != GO {
                return control;
            }
            if RETRY.load(Ordering::SeqCst) {
                return GO;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    GO
}

pub fn pause() {
    CONTROL.store(PAUSE, Ordering::SeqCst);
}

pub fn retry() {
    RETRY.store(true, Ordering::SeqCst);
}

pub fn cancel() {
    if BUSY.load(Ordering::SeqCst) {
        CONTROL.store(CANCEL, Ordering::SeqCst);
        return;
    }
    if let Some(root) = self_update::root() {
        updater::discard(&root);
    }
    change(|view| {
        view.done = 0;
        view.status = Status::Available;
    });
}

pub fn restart(cx: &mut App) {
    let Some(program) = self_update::appimage().or_else(self_update::program) else {
        return;
    };
    let mut command = hydra_core::process::command("/bin/sh");
    command
        .arg("-c")
        .arg("while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec \"$0\"")
        .arg(&program)
        .arg(std::process::id().to_string());
    for variable in [handover::STARTED_ENV, handover::PACKAGED_ENV] {
        command.env_remove(variable);
    }
    match crate::services::error_screen::spawn_detached(&mut command) {
        Ok(_) => quit::request(cx, true),
        Err(error) => log::error!(target: "updates", "could not restart: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::MutexGuard;

    fn downloading() -> MutexGuard<'static, ()> {
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
        BUSY.store(true, Ordering::SeqCst);
        CONTROL.store(GO, Ordering::SeqCst);
        guard
    }

    #[test]
    fn pause_ends_the_wait_for_a_connection() {
        let _guard = downloading();
        pause();
        assert_eq!(wait(), PAUSE);
        assert_eq!(view().status, Status::Waiting);
    }

    #[test]
    fn cancel_during_a_download_is_left_to_the_download() {
        let _guard = downloading();
        change(|view| {
            view.status = Status::Downloading;
            view.done = 5;
        });
        cancel();
        assert_eq!((view().status, view().done), (Status::Downloading, 5));
        assert_eq!(wait(), CANCEL);
    }

    #[test]
    fn retry_ends_the_wait_early() {
        let _guard = downloading();
        let waiting = std::thread::spawn(wait);
        while !waiting.is_finished() {
            retry();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(waiting.join().unwrap(), GO);
        assert!(view().retry_in > 1, "{}", view().retry_in);
    }

    #[test]
    fn a_wait_starts_from_the_full_countdown_without_an_old_speed() {
        let _guard = downloading();
        change(|view| view.speed = 1000);
        pause();
        wait();
        assert_eq!((view().retry_in, view().speed), (RETRY_SECONDS, 0));
    }

    #[test]
    fn each_problem_has_its_own_status() {
        let text = || String::from("x");
        assert_eq!(
            [
                UpdateError::Connection(text()),
                UpdateError::Disk(text()),
                UpdateError::Mismatch,
                UpdateError::NeedsPackage,
            ]
            .map(|error| failure(&error)),
            [
                Status::Unreachable,
                Status::Failed,
                Status::Mismatch,
                Status::NeedsPackage,
            ]
        );
    }

    #[test]
    fn the_mark_on_about_shows_only_for_an_update() {
        for status in [
            Status::Idle,
            Status::Checking,
            Status::Unreachable,
            Status::UpToDate,
        ] {
            assert!(!needs_attention(status), "{status:?}");
        }
        for status in [
            Status::Available,
            Status::Paused,
            Status::Ready,
            Status::Mismatch,
            Status::DidNotStart,
            Status::NeedsPackage,
        ] {
            assert!(needs_attention(status), "{status:?}");
        }
    }
}

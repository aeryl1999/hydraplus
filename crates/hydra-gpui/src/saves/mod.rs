//! Save snapshots in the user's own folder (`hydra_cloud_save::local`): one
//! when a game closes, more on a button or the hotkey, and the newest one
//! back in place before a launch.
//!
//! `page` is the sidebar's Saves; `panel` a game's snapshots and the settings;
//! `questions` what is asked over the window: where the folder goes, and
//! which save to continue.

pub mod choices;
mod keep;
mod page;
mod panel;
mod questions;
mod reload;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gpui::{App, SharedString};
use hydra_cloud_save::Ctx;
use hydra_cloud_save::launch::PreparedPrefix;
use hydra_cloud_save::local::store::Cause;
use hydra_cloud_save::local::{self, Launch, Side, Taken};
use hydra_cloud_save::model::GameId;
use serde_json::Value;

use crate::app::{self, tr, tr_with};
use crate::services::hydra_toast as toast;
use crate::services::notify;
use crate::{nav, shell, ui_thread};

pub use page::SavesPage;
pub(crate) use page::read;
pub(crate) use panel::{
    NOTE_LENGTH, SnapshotRow, Snapshots, add_folder, big_picture_panel, big_picture_settings,
    changed, exclude, picker, remove_folder, update_game, update_general, with_big_picture_list,
    with_location,
};
pub use panel::{game_panel, general, settings_panel};
pub use questions::entity;
pub(crate) use questions::{HeldLaunch, held_launch};
pub(crate) use reload::Reload;

/// Games write their last save while they shut down.
const AFTER_CLOSE: Duration = Duration::from_secs(2);

pub fn install(cx: &mut App) {
    panel::install(cx);
    questions::install(cx);
    std::thread::spawn(timer);
}

/// How often the running games are looked at.
const TICK: Duration = Duration::from_secs(30);

/// Snapshots the running games as often as each asks. A failure is only
/// logged: the game is on screen, and the next one comes by itself.
fn timer() {
    hydra_cloud_save::lower_priority();
    let mut since = HashMap::new();
    loop {
        std::thread::sleep(TICK);
        // nothing runs almost always: don't even read the settings
        let running = crate::services::games::running_keys();
        if running.is_empty() {
            since.clear();
            continue;
        }
        let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
            continue;
        };
        let settings = local::settings(&ctx);
        if settings.folder.is_none() {
            since.clear();
            continue;
        }
        let game = |key: &str| {
            let (shop, object_id) = key.split_once(':')?;
            supports(shop).then(|| GameId::new(shop, object_id))
        };
        let every = |key: &str| game(key).map_or(0, |id| settings.timer_of(&id));
        for id in local::due(&mut since, &running, Instant::now(), every)
            .iter()
            .filter_map(|key| game(key))
        {
            match local::take_automatic(&ctx, &id, Cause::Interval) {
                Ok(Taken::New(_)) => ui_thread::invoke(panel::changed),
                Ok(_) => {}
                Err(error) => log::warn!("[Saves] timed snapshot: {error}"),
            }
        }
    }
}

/// Classics keep their saves with their emulator.
// No emulator saves yet; the providers in `hydra_cloud_save::emulator`
// find them already.
pub fn supports(shop: &str) -> bool {
    shop != "launchbox"
}

/// What the user reads for one of `hydra_cloud_save`'s errors. UI thread
/// only (it translates): a worker hands the error back as it is.
pub(crate) fn message(error: &hydra_cloud_save::Error) -> SharedString {
    let code: String = error
        .message
        .chars()
        .take_while(|c| c.is_ascii_lowercase() || *c == '_')
        .collect();
    if code == "local_saves_no_folder" {
        return tr("saves.page_no_folder");
    }
    let key = match code.as_str() {
        "local_saves_disk_full"
        | "local_saves_folder_missing"
        | "local_saves_not_a_save_folder"
        | "local_saves_folder_not_empty"
        | "local_saves_newer_format"
        | "local_saves_changing"
        | "local_saves_game_running"
        | "local_saves_snapshot_incomplete"
        | "local_saves_file_damaged"
        | "local_saves_no_place"
        | "local_saves_bad_pattern"
        | "local_saves_exclude_nothing" => &code["local_saves_".len()..],
        "cloud_save_restore_prefix_unresolved"
        | "cloud_save_restore_prefix_invalid"
        | "cloud_save_restore_profile_unresolved" => "no_prefix",
        "cloud_save_custom_path_empty" => "folder_empty",
        c if c.starts_with("cloud_save_custom_path") && c.ends_with("overlap") => "folder_known",
        _ => return error.message.clone().into(),
    };
    tr(&format!("saves.error_{key}"))
}

fn failed(what: &str, title: SharedString, error: &hydra_cloud_save::Error, cx: &mut App) {
    log::error!("[Saves] {what}: {error}");
    let body = message(error);
    if !cx.windows().iter().any(|w| is_active(*w, cx)) {
        notify::show_silent(title.to_string(), body.to_string());
    }
    toast::error_with(title, body, toast::DEFAULT_MS, cx);
}

fn is_active(window: gpui::AnyWindowHandle, cx: &mut App) -> bool {
    window
        .update(cx, |_, window, _| window.is_window_active())
        .unwrap_or(false)
}

/// The title of a game in the library.
fn title(ctx: &Ctx, id: &GameId) -> String {
    ctx.game(id)
        .and_then(|g| g.get("title").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| id.object_id.clone())
}

// ---- taking snapshots ----

/// A session ended (the watcher's thread).
pub fn game_closed(id: GameId) {
    if !supports(&id.shop) {
        return;
    }
    std::thread::spawn(move || {
        hydra_cloud_save::lower_priority();
        let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
            return;
        };
        let settings = local::settings(&ctx);
        if settings.folder.is_none() || settings.game(&id).off {
            return;
        }
        std::thread::sleep(AFTER_CLOSE);
        let result = local::take_automatic(&ctx, &id, Cause::Closed);
        let title = title(&ctx, &id);
        ui_thread::invoke(move |cx| {
            match &result {
                Ok(Taken::New(snapshot)) if snapshot.size() > local::LARGE_BYTES => {
                    // once per run: the panel says it too
                    static TOLD: Mutex<Vec<String>> = Mutex::new(Vec::new());
                    let mut told = TOLD.lock().unwrap_or_else(|e| e.into_inner());
                    if !told.contains(&id.level_key()) {
                        told.push(id.level_key());
                        toast::warning(
                            tr_with(
                                "saves.large",
                                &[
                                    ("game", title.as_str().into()),
                                    ("size", size(snapshot.size()).into()),
                                ],
                            ),
                            cx,
                        );
                    }
                }
                Ok(_) => {}
                Err(error) => failed(
                    "automatic snapshot",
                    tr_with("saves.take_failed", &[("game", title.as_str().into())]),
                    error,
                    cx,
                ),
            }
            panel::changed(cx);
        });
    });
}

/// "Snapshot now": the answer comes as a toast, and as a notification when
/// the user is in a game.
pub fn take_now(id: GameId) {
    std::thread::spawn(move || {
        hydra_cloud_save::lower_priority();
        let Some(ctx) = hydra_cloud_save::ctx::try_ctx() else {
            return;
        };
        if local::settings(&ctx).folder.is_none() {
            ui_thread::invoke(questions::ask_folder);
            return;
        }
        let result = local::take(&ctx, &id);
        let title = title(&ctx, &id);
        let running = ctx.game_running(&id);
        ui_thread::invoke(move |cx| {
            let game = [("game", title.as_str().into())];
            match result {
                Ok(Taken::New(_) | Taken::Unchanged) => {
                    LAST_TAKEN
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get_or_insert_with(HashMap::new)
                        .insert(
                            id.level_key(),
                            chrono::Local::now().format("%H:%M:%S").to_string(),
                        );
                    let text = tr_with("saves.taken", &game);
                    if running {
                        notify::show_silent(text.to_string(), tr("saves.taken_body").to_string());
                    }
                    toast::success(text, cx);
                }
                Ok(Taken::NoSaves) => {
                    let text = tr_with("saves.none_found", &game);
                    if running {
                        notify::show_silent(
                            text.to_string(),
                            tr("saves.none_found_body").to_string(),
                        );
                    }
                    toast::show(
                        toast::Kind::Warning,
                        text,
                        Some(tr("saves.none_found_body")),
                        toast::DEFAULT_MS,
                        cx,
                    );
                }
                Err(error) => failed(
                    "manual snapshot",
                    tr_with("saves.take_failed", &game),
                    &error,
                    cx,
                ),
            }
            panel::changed(cx);
        });
    });
}

pub fn use_or_create_folder(folder: std::path::PathBuf, cx: &mut App) {
    let name = tr("saves.folder_name").to_string();
    ui_thread::spawn_local(
        cx,
        move || {
            let ctx = hydra_cloud_save::ctx::try_ctx()
                .ok_or_else(|| hydra_cloud_save::Error::new("local_saves_no_context"))?;
            match local::use_folder(&ctx, &folder, false) {
                Err(e) if e.contains("local_saves_not_a_save_folder") => {
                    let inside = folder.join(name);
                    local::use_folder(&ctx, &inside, false)
                        .or_else(|_| local::use_folder(&ctx, &inside, true))
                        .map(|()| inside)
                }
                opened => opened.map(|()| folder),
            }
        },
        |result, cx| {
            match result {
                Ok(folder) => {
                    std::thread::spawn(crate::screenshots::input::restart);
                    toast::success(
                        tr_with(
                            "saves.folder_set",
                            &[("folder", folder.to_string_lossy().as_ref().into())],
                        ),
                        cx,
                    );
                }
                Err(error) => failed("folder", tr("saves.settings_failed"), &error, cx),
            }
            panel::changed(cx);
        },
    );
}

/// The folder's trouble, not one game's: every other game would fail too.
fn folder_trouble(error: &hydra_cloud_save::Error) -> bool {
    [
        "local_saves_no_folder",
        "local_saves_folder_missing",
        "local_saves_disk_full",
    ]
    .iter()
    .any(|code| error.contains(code))
}

/// "Scan saves": a snapshot of every library game whose saves changed, one
/// at a time and behind everything else. `done` gets how many were new.
pub fn scan_all(ids: Vec<GameId>, done: impl FnOnce(&mut App) + Send + 'static) {
    std::thread::spawn(move || {
        hydra_cloud_save::lower_priority();
        let mut new = 0;
        let mut problem = None;
        if let Some(ctx) = hydra_cloud_save::ctx::try_ctx() {
            let settings = local::settings(&ctx);
            for id in ids.iter().filter(|id| !settings.game(id).off) {
                match local::take_automatic(&ctx, id, Cause::Scan) {
                    Ok(Taken::New(_)) => new += 1,
                    Ok(_) => {}
                    // a game without save rules or a prefix yet; the rest go on
                    Err(error) => {
                        log::warn!("[Saves] scan of {}: {error}", id.level_key());
                        if folder_trouble(&error) {
                            problem = Some(error);
                            break;
                        }
                    }
                }
            }
        }
        ui_thread::invoke(move |cx| {
            match &problem {
                Some(error) => failed("scan", tr("saves.scan_failed"), error, cx),
                None => toast::success(app::tr_count("saves.scanned", f64::from(new), &[]), cx),
            }
            panel::changed(cx);
            done(cx);
        });
    });
}

/// The last manual snapshots of this run, by game, for the overlay.
static LAST_TAKEN: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// The overlay's line: what the hotkey does, or when it last did it. (The
/// overlay takes no clicks on Linux, so it has no button.)
pub fn overlay_text(key: &str) -> SharedString {
    if !hotkey_wanted() {
        return "—".into();
    }
    let last = LAST_TAKEN.lock().unwrap_or_else(|e| e.into_inner());
    match last.as_ref().and_then(|l| l.get(key)) {
        Some(at) => tr_with("saves.overlay_taken", &[("time", at.as_str().into())]),
        None => tr("saves.overlay_hint"),
    }
}

/// Saves are kept, so Ctrl + F9 has something to do.
pub fn hotkey_wanted() -> bool {
    hydra_cloud_save::ctx::try_ctx().is_some_and(|ctx| local::settings(&ctx).folder.is_some())
}

/// The hotkey: every library game that runs now.
pub fn take_running() {
    for key in crate::services::games::running_keys() {
        if let Some((shop, object_id)) = key.split_once(':')
            && supports(shop)
        {
            take_now(GameId::new(shop, object_id));
        }
    }
}

// ---- before a launch ----

/// What the user answered to a question that held a launch; the launch they
/// asked for then finds it here.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Answer {
    /// Continue from this snapshot; None: from the saves on this PC.
    From(Option<String>),
    /// Don't wait for the snapshot that is arriving.
    GoAhead,
}

static ANSWERS: Mutex<Option<HashMap<String, Answer>>> = Mutex::new(None);

fn answers<T>(f: impl FnOnce(&mut HashMap<String, Answer>) -> T) -> T {
    let mut answers = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    f(answers.get_or_insert_with(HashMap::new))
}

/// `answer`, then the launch again.
pub(crate) fn play_with(id: &GameId, answer: Answer, cx: &mut App) {
    answers(|a| a.insert(id.level_key(), answer));
    crate::services::games::play(&id.shop, &id.object_id, cx);
}

/// Brings the game's saves up to date on the launch's thread. False: the
/// launch waits for the user (the question is up).
pub fn before_launch(ctx: &Ctx, id: &GameId, executable: &str, prepared: &PreparedPrefix) -> bool {
    let answer = answers(|a| a.remove(&id.level_key()));
    if matches!(answer, Some(Answer::GoAhead)) {
        return true;
    }
    let title = title(ctx, id);
    if let Some(Answer::From(from)) = answer {
        let chosen = local::choose(ctx, id, executable, prepared, from.as_deref());
        let ok = chosen.is_ok();
        ui_thread::invoke(move |cx| {
            if let Err(error) = &chosen {
                let title = tr_with("saves.restore_failed", &[("game", title.as_str().into())]);
                failed("the chosen save", title, error, cx);
            }
            panel::changed(cx);
        });
        return ok;
    }
    match local::before_launch(ctx, id, executable, prepared) {
        Ok(Launch::Ready) => {
            ui_thread::invoke(panel::changed);
            true
        }
        Ok(question) => {
            let id = id.clone();
            ui_thread::invoke(move |cx| {
                if crate::big_picture::ask_save(&id, &title, &question, cx) {
                    return;
                }
                let path = format!(
                    "/game/{}/{}?title={}",
                    id.shop,
                    id.object_id,
                    nav::encode(&title)
                );
                shell::focus_main_and_navigate(path, cx);
                questions::ask_save(id, title, question, cx);
            });
            false
        }
        // playing without the other PC's save forks it, and that is asked
        // about later: no reason to keep the user from playing
        Err(error) => {
            ui_thread::invoke(move |cx| {
                let title = tr_with("saves.sync_failed", &[("game", title.as_str().into())]);
                failed("before the launch", title, &error, cx);
            });
            true
        }
    }
}

// ---- how things read ----

pub(crate) fn size(bytes: u64) -> String {
    crate::data::format_bytes(bytes as f64)
}

/// A UTC time as the user reads it: the day and the time here.
pub(crate) fn when(iso: &str) -> SharedString {
    use chrono::{DateTime, Local};
    let Ok(time) = DateTime::parse_from_rfc3339(iso) else {
        return iso.to_string().into();
    };
    let time = time.with_timezone(&Local);
    let days = (Local::now().date_naive() - time.date_naive()).num_days();
    let clock = time.format("%H:%M").to_string();
    match days {
        0 => tr_with("saves.today", &[("time", clock.as_str().into())]),
        1 => tr_with("saves.yesterday", &[("time", clock.as_str().into())]),
        _ => time.format("%Y-%m-%d %H:%M").to_string().into(),
    }
}

pub(crate) fn side_details(side: &Side) -> SharedString {
    format!(
        "{} · {} · {}",
        when(&side.at),
        files(side.files),
        size(side.size)
    )
    .into()
}

fn files(count: usize) -> SharedString {
    app::tr_count("saves.files", count as f64, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// The bug: a scan with no save folder said "0 new snapshots".
        #[test]
        fn folder_trouble_stops_a_scan_and_a_games_does_not(detail in "(: [ -~]{0,30})?") {
            let error = |code: &str| hydra_cloud_save::Error::new(format!("{code}{detail}"));
            for code in ["no_folder", "folder_missing", "disk_full"] {
                let full = format!("local_saves_{code}");
                prop_assert!(folder_trouble(&error(&full)), "{}", full);
            }
            prop_assert!(!folder_trouble(&error("local_saves_changing")));
        }
    }
}

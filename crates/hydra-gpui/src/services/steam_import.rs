use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{AnyElement, App, SharedString, div, px};
use hydra_core::achievement_watcher::SteamHistory;
use hydra_core::api::{ApiError, HydraApi, Options};
use hydra_core::integrations::SteamStatus;
use hydra_core::steam_sync_run::INTEGRATION_ENDPOINT;
use hydra_db::keys;
use serde_json::{Value, json};

use crate::app::{tr, tr_count};
use crate::components::{ButtonTheme, button, toast};
use crate::pages::settings::group;
use crate::theme::{self, hex};
use crate::{app, ui_thread};

#[derive(Clone)]
enum State {
    Idle,
    Importing,
    Done(SharedString),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static CHECKING: AtomicBool = AtomicBool::new(false);
static SYNCING_HISTORY: AtomicBool = AtomicBool::new(false);

fn state() -> State {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_state(state: State, cx: &mut App) {
    *STATE.lock().unwrap_or_else(|e| e.into_inner()) = state;
    cx.refresh_windows();
}

pub fn startup() {
    let (db, api) = (app::db(), app::api());
    hydra_core::steam_local_playtime::install(db.clone(), || {
        ui_thread::invoke(crate::shell::reload_library)
    });
    check(db, api);
}

pub fn library_opened() {
    super::steam_install_watch::watch_libraries();
    check(app::db(), app::api());
}

fn check(db: std::sync::Arc<hydra_db::Db>, api: std::sync::Arc<hydra_core::api::HydraApi>) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("steam-import-link".into())
        .spawn(move || {
            hydra_cloud_save::lower_priority();
            hydra_core::steam_local_playtime::refresh();
            let linked = hydra_core::steam_import::link_detected(&db, &api);
            CHECKING.store(false, Ordering::SeqCst);
            if linked.linked.is_empty() {
                return;
            }
            super::achievements::after_scan(&linked.linked, &[]);
            ui_thread::invoke(crate::shell::reload_library);
        });
    if let Err(error) = spawned {
        CHECKING.store(false, Ordering::SeqCst);
        log::warn!(target: "steam-import", "Steam check: {error}");
    }
}

pub fn before_launch(game: Option<&Value>) {
    let Some(game) = game
        .and_then(Value::as_object)
        .filter(|game| hydra_core::steam_import::is_marked(game))
    else {
        return;
    };
    if let Some(object_id) = game.get("objectId").and_then(Value::as_str) {
        super::achievements::on_game_opened(&hydra_db::keys::game("steam", object_id));
    }
    let spawned = std::thread::Builder::new()
        .name("steam-local-playtime".into())
        .spawn(|| {
            hydra_core::steam_local_playtime::refresh();
        });
    if let Err(error) = spawned {
        log::warn!(target: "steam-import", "playtime before launch: {error}");
    }
}

pub fn play_through_steam(game: Option<&Value>) -> bool {
    let Some(url) = game
        .and_then(Value::as_object)
        .and_then(hydra_core::steam_import::launch_url)
    else {
        return false;
    };
    ui_thread::spawn(
        "launch-through-steam",
        move || hydra_launch::steam_protocol::open_external(&url),
        |opened, cx| {
            if !opened {
                toast::error(tr("steam_import.launch_failed"), cx);
            }
        },
    );
    true
}

fn import(cx: &mut App) {
    if crate::library_modals::is_scanning(cx) {
        toast::warning(tr("steam_import.scan_running"), cx);
        return;
    }
    if matches!(state(), State::Importing) {
        return;
    }
    set_state(State::Importing, cx);
    super::steam_install_watch::watch_libraries();
    let (db, api) = (app::db(), app::api());
    ui_thread::spawn(
        "steam-import",
        move || {
            let imported = hydra_core::steam_import::import_detected(&db, &api);
            hydra_core::steam_local_playtime::apply_detected(&db);
            let linked: Vec<_> = imported
                .linked
                .iter()
                .filter(|g| !g.executable_path.is_empty())
                .cloned()
                .collect();
            super::achievements::after_scan(&linked, &imported.added);
            imported
        },
        |imported, cx| {
            crate::shell::reload_library(cx);
            let added = imported.added.len();
            let (text, good) = if imported.failed > 0 {
                let failed = imported.failed as f64;
                (tr_count("steam_import.failed", failed, &[]), false)
            } else if added > 0 {
                (tr_count("steam_import.added", added as f64, &[]), true)
            } else if imported.total > 0 {
                (tr("steam_import.up_to_date"), true)
            } else {
                (tr("steam_import.none"), false)
            };
            if good {
                toast::success(text.clone(), cx);
            } else {
                toast::warning(text.clone(), cx);
            }
            set_state(State::Done(text), cx);
        },
    );
}

#[derive(Clone, Copy, PartialEq)]
pub enum SyncAccess {
    SignedOut,
    NotConnected,
    Ready,
}

static STEAM_CONNECTED: Mutex<Option<bool>> = Mutex::new(None);
static CONNECTION_CHECKED: Mutex<Option<Instant>> = Mutex::new(None);

fn set_connected(connected: Option<bool>) {
    let mut current = STEAM_CONNECTED.lock().unwrap_or_else(|e| e.into_inner());
    if *current != connected {
        *current = connected;
        ui_thread::invoke(|cx| cx.refresh_windows());
    }
}

pub fn session_changed() {
    set_connected(None);
    *CONNECTION_CHECKED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub fn sync_access() -> SyncAccess {
    let api = app::api();
    if !api.is_logged_in() {
        return SyncAccess::SignedOut;
    }
    match *STEAM_CONNECTED.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(true) => return SyncAccess::Ready,
        Some(false) => return SyncAccess::NotConnected,
        None => {}
    }
    let mut checked = CONNECTION_CHECKED.lock().unwrap_or_else(|e| e.into_inner());
    if checked.is_none_or(|at| at.elapsed() > ACCOUNT_RETRY) {
        *checked = Some(Instant::now());
        std::thread::spawn(move || {
            if let Err(error) = linked_steam_account(&api) {
                log::warn!(target: "steam-import", "Steam connection: {error}");
            }
        });
    }
    SyncAccess::Ready
}

fn linked_steam_account(api: &HydraApi) -> Result<Option<String>, ApiError> {
    let linked = match api.get(INTEGRATION_ENDPOINT, &[], Options::default()) {
        Ok(value) => {
            let status = SteamStatus::parse(&value);
            status.connected.then_some(status.steam_id64)
        }
        Err(ApiError::Status { status: 404, .. }) => None,
        Err(error) => return Err(error),
    };
    set_connected(Some(linked.is_some()));
    Ok(linked)
}

fn resolve_account(api: &HydraApi) -> Result<Option<String>, ApiError> {
    let linked = if api.is_logged_in() {
        linked_steam_account(api)?
    } else {
        None
    };
    let Some(steam) = hydra_core::steam_link::SteamPaths::detect().steam else {
        return Ok(None);
    };
    let steam = steam.to_string_lossy();
    Ok(hydra_cloud_save::steam::pick_account(
        linked.as_deref(),
        hydra_cloud_save::steam::store_user_context(&steam),
        hydra_cloud_save::steam::auto_login_account(&steam),
    ))
}

fn saved_account(saved: Option<&Value>, user: &str) -> Option<String> {
    let saved = saved?;
    (saved.get("user").and_then(Value::as_str) == Some(user))
        .then(|| saved.get("account").and_then(Value::as_str))
        .flatten()
        .map(str::to_string)
}

struct CheckedAccount {
    user: String,
    epoch: u64,
    expires: Instant,
    account: Option<String>,
}

static CHECKED_ACCOUNT: Mutex<Option<CheckedAccount>> = Mutex::new(None);
static ACCOUNT_EPOCH: AtomicU64 = AtomicU64::new(0);
const ACCOUNT_TTL: Duration = Duration::from_secs(600);
const ACCOUNT_RETRY: Duration = Duration::from_secs(60);

pub fn linked_account_changed(connected: bool) {
    set_connected(Some(connected));
    ACCOUNT_EPOCH.fetch_add(1, Ordering::SeqCst);
}

pub fn checked_account() -> Option<String> {
    let (db, api) = (app::db(), app::api());
    let user = if api.is_logged_in() {
        db.get::<Value>(keys::USER)
            .and_then(|user| user.get("id").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let mut cached = CHECKED_ACCOUNT.lock().unwrap_or_else(|e| e.into_inner());
    let epoch = ACCOUNT_EPOCH.load(Ordering::SeqCst);
    if let Some(hit) = cached
        .as_ref()
        .filter(|c| c.user == user && c.epoch == epoch && c.expires > Instant::now())
    {
        return hit.account.clone();
    }
    let saved = db.get::<Value>(keys::STEAM_ACHIEVEMENTS_ACCOUNT);
    let (account, ttl) = match resolve_account(&api) {
        Ok(account) => {
            let next = json!({ "user": user, "account": account });
            if saved.as_ref() != Some(&next)
                && let Err(error) = db.put(keys::STEAM_ACHIEVEMENTS_ACCOUNT, &next)
            {
                log::warn!(target: "steam-import", "could not keep the Steam account: {error}");
            }
            (account, ACCOUNT_TTL)
        }
        Err(error) => {
            log::warn!(target: "steam-import", "linked Steam account: {error}");
            (saved_account(saved.as_ref(), &user), ACCOUNT_RETRY)
        }
    };
    *cached = Some(CheckedAccount {
        user,
        epoch,
        expires: Instant::now() + ttl,
        account: account.clone(),
    });
    account
}

fn run_history_sync(api: &HydraApi, only: Option<&str>) -> Option<Option<SteamHistory>> {
    match linked_steam_account(api) {
        Ok(linked) => {
            let account = hydra_cloud_save::steam::pick_account(
                Some(linked?.as_str()),
                Default::default(),
                None,
            )?;
            Some(super::achievements::sync_steam_history(&account, only))
        }
        Err(error) => {
            log::error!(target: "steam-import", "linked Steam account: {error}");
            Some(None)
        }
    }
}

pub fn is_syncing_history() -> bool {
    SYNCING_HISTORY.load(Ordering::SeqCst)
}

pub fn sync_history(only: Option<String>, cx: &mut App) {
    if !app::api().is_logged_in() {
        toast::warning(tr("steam_import.history_sign_in"), cx);
        return;
    }
    if SYNCING_HISTORY.swap(true, Ordering::SeqCst) {
        return;
    }
    cx.refresh_windows();
    let api = app::api();
    ui_thread::spawn(
        "steam-history",
        move || {
            hydra_cloud_save::lower_priority();
            run_history_sync(&api, only.as_deref())
        },
        |result, cx| {
            SYNCING_HISTORY.store(false, Ordering::SeqCst);
            match result {
                None => toast::warning(tr("steam_import.history_no_account"), cx),
                Some(None) => toast::error(tr("steam_import.history_failed"), cx),
                Some(Some(done)) if done.failed > 0 => {
                    toast::warning(tr("steam_import.history_failed"), cx)
                }
                Some(Some(done)) if done.achievements > 0 => toast::success(
                    tr_count("steam_import.history_added", done.achievements as f64, &[]),
                    cx,
                ),
                Some(Some(_)) => toast::success(tr("steam_import.history_up_to_date"), cx),
            }
            crate::shell::reload_library(cx);
            cx.refresh_windows();
        },
    );
}

pub fn settings_panel() -> AnyElement {
    let syncing = is_syncing_history();
    let access = sync_access();
    let state = state();
    let importing = matches!(state, State::Importing);
    let text = match state {
        State::Done(text) => text,
        _ => tr("steam_import.text"),
    };
    let games = group(tr("steam_import.group")).child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div().flex().child(
                    button("steam-import", ButtonTheme::Outline)
                        .glyph("steam-logo", 16.)
                        .label(if importing {
                            tr("steam_import.importing")
                        } else {
                            tr("steam_import.import")
                        })
                        .disabled(importing)
                        .on_click(|_, _, cx| import(cx)),
                ),
            )
            .child(
                div()
                    .text_size(px(theme::SMALL_SIZE))
                    .text_color(theme::with_alpha(hex(theme::BODY), 0.7))
                    .child(text),
            ),
    );
    let history = group(tr("steam_import.history_group")).child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div().flex().child(
                    button("steam-history", ButtonTheme::Outline)
                        .glyph("sync", 16.)
                        .label(if syncing {
                            tr("steam_import.history_syncing")
                        } else {
                            tr("steam_import.history_sync")
                        })
                        .disabled(syncing || access != SyncAccess::Ready)
                        .on_click(|_, _, cx| sync_history(None, cx)),
                ),
            )
            .child(
                div()
                    .text_size(px(theme::SMALL_SIZE))
                    .text_color(theme::with_alpha(hex(theme::BODY), 0.7))
                    .child(tr(match access {
                        SyncAccess::SignedOut => "steam_import.history_text_sign_in",
                        SyncAccess::NotConnected => "steam_import.history_text_connect",
                        SyncAccess::Ready => "steam_import.history_text",
                    })),
            ),
    );
    div()
        .flex()
        .flex_col()
        .gap(px(24.))
        .child(games)
        .child(history)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn a_saved_account_is_only_used_for_the_same_user(
            saved_user in "[a-c]{0,2}",
            user in "[a-c]{0,2}",
            account in prop::option::of("[1-9][0-9]{0,8}"),
        ) {
            let saved = json!({ "user": saved_user, "account": account });
            let expected = account.filter(|_| saved_user == user);
            prop_assert_eq!(saved_account(Some(&saved), &user), expected);
            prop_assert_eq!(saved_account(None, &user), None);
        }
    }
}

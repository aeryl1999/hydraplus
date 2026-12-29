//! The Steam install folder and the Steam accounts this machine knows, for
//! the `<storeUserId>` save paths and Steam account variants.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

const STEAM_INDIVIDUAL_ACCOUNT_BASE: u64 = 76_561_197_960_265_728;
const MAX_ACCOUNT_ID_32: u64 = 4_294_967_295;

/// `KnownStoreAccount`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownStoreAccount {
    pub store: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id32: Option<String>,
    pub source: String,
}

/// `StoreUserContext`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreUserContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<KnownStoreAccount>,
    pub known: Vec<KnownStoreAccount>,
}

pub fn steam_location() -> Option<String> {
    #[cfg(windows)]
    {
        let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
        let key = hkcu.open_subkey(r"Software\Valve\Steam").ok()?;
        let value: String = key.get_value("SteamPath").ok()?;
        (!value.is_empty()).then_some(value)
    }
    #[cfg(target_os = "macos")]
    {
        Some(
            Path::new(&crate::paths::home_dir())
                .join("Library/Application Support/Steam")
                .to_string_lossy()
                .into_owned(),
        )
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let home = crate::paths::home_dir();
        let home = Path::new(&home);
        let candidates = [
            home.join(".steam/steam"),
            home.join(".local/share/Steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
            home.join("snap/steam/common/.local/share/Steam"),
        ];
        let found = candidates
            .iter()
            .find(|p| p.exists())
            .unwrap_or(&candidates[0]);
        Some(found.to_string_lossy().into_owned())
    }
}

pub fn to_steam_account(steam_id64: &str, source: &str) -> Option<KnownStoreAccount> {
    if steam_id64.len() != 17 || !steam_id64.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: u64 = steam_id64.parse().ok()?;
    let account = parsed.checked_sub(STEAM_INDIVIDUAL_ACCOUNT_BASE)?;
    (account <= MAX_ACCOUNT_ID_32).then(|| KnownStoreAccount {
        store: "steam".into(),
        steam_id64: Some(steam_id64.to_string()),
        account_id32: Some(account.to_string()),
        source: source.to_string(),
    })
}

fn to_steam_account_from_account_id(account_id32: &str) -> Option<KnownStoreAccount> {
    if account_id32.is_empty()
        || account_id32.len() > 10
        || !account_id32.bytes().all(|b| b.is_ascii_digit())
        || (account_id32.len() > 1 && account_id32.starts_with('0'))
    {
        return None;
    }
    let parsed: u64 = account_id32.parse().ok()?;
    (parsed <= MAX_ACCOUNT_ID_32).then(|| KnownStoreAccount {
        store: "steam".into(),
        steam_id64: Some((STEAM_INDIVIDUAL_ACCOUNT_BASE + parsed).to_string()),
        account_id32: Some(account_id32.to_string()),
        source: "userdata-folder".into(),
    })
}

enum Vdf {
    Text(String),
    Object(Vec<(String, Vdf)>),
}

fn tokenize(content: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut chars = content.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '{' || c == '}' {
            tokens.push(c.to_string());
            chars.next();
            continue;
        }
        if c != '"' {
            return None;
        }
        chars.next();
        let mut value = String::new();
        let mut closed = false;
        while let Some(current) = chars.next() {
            if current == '"' {
                closed = true;
                break;
            }
            if current == '\\' {
                if let Some(escaped) = chars.next() {
                    value.push(escaped);
                    continue;
                }
            }
            value.push(current);
        }
        if !closed {
            return None;
        }
        tokens.push(value);
    }
    Some(tokens)
}

fn parse_object(
    tokens: &[String],
    start: usize,
    nested: bool,
) -> Option<(Vec<(String, Vdf)>, usize)> {
    let mut value = Vec::new();
    let mut index = start;
    while index < tokens.len() {
        if tokens[index] == "}" {
            return nested.then_some((value, index + 1));
        }
        let key = tokens[index].clone();
        if key == "{" {
            return None;
        }
        index += 1;
        if index >= tokens.len() {
            return None;
        }
        if tokens[index] == "{" {
            let (child, next) = parse_object(tokens, index + 1, true)?;
            value.retain(|(k, _): &(String, Vdf)| k != &key);
            value.push((key, Vdf::Object(child)));
            index = next;
            continue;
        }
        if tokens[index] == "}" {
            return None;
        }
        value.retain(|(k, _): &(String, Vdf)| k != &key);
        value.push((key, Vdf::Text(tokens[index].clone())));
        index += 1;
    }
    (!nested).then_some((value, index))
}

fn get_ci<'a>(object: &'a [(String, Vdf)], key: &str) -> Option<&'a Vdf> {
    object
        .iter()
        .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

/// Parses loginusers.vdf.
pub fn parse_store_user_context(content: &str) -> StoreUserContext {
    let Some(tokens) = tokenize(content) else {
        return StoreUserContext::default();
    };
    let Some((root, next)) = parse_object(&tokens, 0, false) else {
        return StoreUserContext::default();
    };
    if next != tokens.len() {
        return StoreUserContext::default();
    }
    let Some(Vdf::Object(users)) = get_ci(&root, "users") else {
        return StoreUserContext::default();
    };
    let parsed: Vec<(KnownStoreAccount, &Vec<(String, Vdf)>)> = users
        .iter()
        .filter_map(|(id, details)| match details {
            Vdf::Object(details) => to_steam_account(id, "known-login").map(|a| (a, details)),
            Vdf::Text(_) => None,
        })
        .collect();
    let most_recent: Vec<_> = parsed
        .iter()
        .filter(|(_, d)| matches!(get_ci(d, "MostRecent"), Some(Vdf::Text(v)) if v == "1"))
        .collect();
    let candidate = if most_recent.len() == 1 {
        Some(most_recent[0].0.clone())
    } else if parsed.len() == 1 {
        Some(parsed[0].0.clone())
    } else {
        None
    };
    let active = candidate.map(|mut a| {
        a.source = "active-login".into();
        a
    });
    let known = parsed
        .into_iter()
        .map(|(account, _)| match &active {
            Some(active) if active.steam_id64 == account.steam_id64 => active.clone(),
            _ => account,
        })
        .collect();
    StoreUserContext { active, known }
}

pub fn store_user_context(steam_path: &str) -> StoreUserContext {
    let root = Path::new(steam_path);
    let context = login_users(root);
    let mut by_id: BTreeMap<String, KnownStoreAccount> = context
        .known
        .iter()
        .filter_map(|a| a.steam_id64.clone().map(|id| (id, a.clone())))
        .collect();
    if let Ok(entries) = std::fs::read_dir(root.join("userdata")) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(account) = to_steam_account_from_account_id(&name) {
                let id = account.steam_id64.clone().unwrap_or_default();
                by_id.entry(id).or_insert(account);
            }
        }
    }
    StoreUserContext {
        active: context.active,
        // 17-digit ids: plain string order is numeric order.
        known: by_id.into_values().collect(),
    }
}

fn account_id32(steam_id64: &str) -> Option<String> {
    to_steam_account(steam_id64, "linked")?.account_id32
}

#[cfg(not(windows))]
pub fn auto_login_account(steam_path: &str) -> Option<KnownStoreAccount> {
    let path = Path::new(steam_path).join("config").join("loginusers.vdf");
    parse_auto_login(&std::fs::read_to_string(path).ok()?)
}

#[cfg(windows)]
pub fn auto_login_account(_steam_path: &str) -> Option<KnownStoreAccount> {
    None
}

#[cfg(any(not(windows), test))]
fn parse_auto_login(content: &str) -> Option<KnownStoreAccount> {
    let (root, _) = parse_object(&tokenize(content)?, 0, false)?;
    let Some(Vdf::Object(users)) = get_ci(&root, "users") else {
        return None;
    };
    let mut chosen = users.iter().filter_map(|(id, details)| match details {
        Vdf::Object(details)
            if matches!(get_ci(details, "AutoLogin"), Some(Vdf::Text(v)) if v == "1") =>
        {
            to_steam_account(id, "active-login")
        }
        _ => None,
    });
    let account = chosen.next()?;
    chosen.next().is_none().then_some(account)
}

pub fn pick_account(
    linked: Option<&str>,
    context: StoreUserContext,
    auto_login: Option<KnownStoreAccount>,
) -> Option<String> {
    if let Some(linked) = linked.and_then(account_id32) {
        return Some(linked);
    }
    context
        .active
        .or(auto_login)
        .or_else(|| match context.known.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        })?
        .account_id32
}

/// The accounts Steam lists in `config/loginusers.vdf`.
#[cfg(not(windows))]
fn login_users(root: &Path) -> StoreUserContext {
    std::fs::read_to_string(root.join("config").join("loginusers.vdf"))
        .map(|c| parse_store_user_context(&c))
        .unwrap_or_default()
}

/// The signed-in Steam account, from the registry. Windows never reads
/// `config/loginusers.vdf`: Kaspersky's behavior detection kills a process
/// that reads it as a Steam stealer (PDM:Trojan.Win32.Generic, LBX-1723).
/// The other accounts come from the `userdata` folders, as on every system.
#[cfg(windows)]
fn login_users(_root: &Path) -> StoreUserContext {
    let active = active_account_id()
        .and_then(|id| to_steam_account_from_account_id(&id.to_string()))
        .map(|mut account| {
            account.source = "active-login".into();
            account
        });
    StoreUserContext {
        known: active.iter().cloned().collect(),
        active,
    }
}

/// `HKCU\Software\Valve\Steam\ActiveProcess\ActiveUser`: the account id of
/// the user signed in to Steam, 0 when Steam isn't running.
#[cfg(windows)]
fn active_account_id() -> Option<u32> {
    let hkcu = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER);
    let key = hkcu
        .open_subkey(r"Software\Valve\Steam\ActiveProcess")
        .ok()?;
    let id: u32 = key.get_value("ActiveUser").ok()?;
    (id != 0).then_some(id)
}

#[cfg(test)]
mod steam_account_tests {
    use super::*;
    use proptest::prelude::*;

    fn id64(account: u32) -> String {
        (STEAM_INDIVIDUAL_ACCOUNT_BASE + u64::from(account)).to_string()
    }

    fn login_users_file(accounts: &std::collections::BTreeMap<u32, bool>, flag: &str) -> String {
        let users: String = accounts
            .iter()
            .map(|(account, on)| {
                format!(
                    "\"{}\" {{ \"{flag}\" \"{}\" }}\n",
                    id64(*account),
                    u8::from(*on)
                )
            })
            .collect();
        format!("\"users\"\n{{\n{users}}}\n")
    }

    proptest! {
        #[test]
        fn the_active_account_is_found_in_old_and_new_steam_files(
            accounts in prop::collection::btree_map(1u32.., any::<bool>(), 1..8),
            new_format in any::<bool>(),
        ) {
            let flag = if new_format { "AutoLogin" } else { "MostRecent" };
            let file = login_users_file(&accounts, flag);
            let picked = pick_account(None, parse_store_user_context(&file), parse_auto_login(&file));
            let on: Vec<u32> = accounts.iter().filter(|(_, on)| **on).map(|(id, _)| *id).collect();
            let expected = match (on.as_slice(), accounts.len()) {
                ([only], _) => Some(only.to_string()),
                (_, 1) => accounts.keys().next().map(u32::to_string),
                _ => None,
            };
            prop_assert_eq!(picked, expected);
        }

        #[test]
        fn the_linked_account_always_wins(
            linked in 1u32..,
            accounts in prop::collection::btree_map(1u32.., any::<bool>(), 0..8),
        ) {
            let file = login_users_file(&accounts, "AutoLogin");
            let picked = pick_account(
                Some(&id64(linked)),
                parse_store_user_context(&file),
                parse_auto_login(&file),
            );
            prop_assert_eq!(picked, Some(linked.to_string()));
        }
    }
}

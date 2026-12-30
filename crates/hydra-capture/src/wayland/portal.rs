//! The ScreenCast portal (org.freedesktop.portal.ScreenCast): the user picks
//! a window to share and the portal hands over its PipeWire stream. One
//! window, the cursor hidden when the portal can; the session stays open
//! until the share is dropped. The portal is asked to remember the window: the
//! single-use restore token from `Start` shares it again without a prompt.
//!
//! Each call answers through a Request object's Response signal; the
//! request path is known in advance (`handle_token`), so the signal is
//! subscribed before the call.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};

use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
/// SourceType WINDOW
const SOURCE_WINDOW: u32 = 2;
/// CursorMode Hidden
const CURSOR_HIDDEN: u32 = 1;
/// PersistMode: until explicitly revoked
const PERSIST_UNTIL_REVOKED: u32 = 2;
/// The first ScreenCast version with persist_mode
const PERSIST_VERSION: u32 = 4;

#[derive(Debug)]
pub enum ShareError {
    /// The user closed or cancelled the prompt (or the portal refused).
    Cancelled,
    /// No ScreenCast portal on the session bus.
    Unavailable,
    Failed(String),
}

impl ShareError {
    /// A share that wasn't granted: portal_unavailable when there is no
    /// portal, else share_cancelled.
    pub fn failure(&self) -> super::Failure {
        match self {
            ShareError::Unavailable => super::Failure::PortalUnavailable,
            ShareError::Cancelled | ShareError::Failed(_) => super::Failure::ShareCancelled,
        }
    }
}

impl From<zbus::Error> for ShareError {
    fn from(error: zbus::Error) -> Self {
        ShareError::Failed(error.to_string())
    }
}

/// A granted window share: the portal session, the stream's PipeWire node
/// and the remote to reach it. Dropping it closes the session.
pub struct PortalShare {
    connection: Connection,
    session: OwnedObjectPath,
    pub node_id: u32,
    /// OpenPipeWireRemote's socket (taken by the stream).
    pub remote: Option<OwnedFd>,
    /// The stream's size, when the portal tells it.
    pub size: Option<(i32, i32)>,
    /// What shares this window again, once.
    pub restore_token: Option<String>,
}

impl Drop for PortalShare {
    fn drop(&mut self) {
        let closed = Proxy::new(
            &self.connection,
            DEST,
            self.session.as_ref(),
            "org.freedesktop.portal.Session",
        )
        .and_then(|session| session.call_method("Close", &()).map(|_| ()));
        if let Err(error) = closed {
            log::debug!("Could not close the ScreenCast session: {error}");
        }
    }
}

/// Whether the session bus has a ScreenCast portal.
pub fn available(connection: &Connection) -> bool {
    Proxy::new(connection, DEST, PATH, SCREENCAST)
        .and_then(|proxy| proxy.get_property::<u32>("version"))
        .is_ok()
}

/// One window on the session bus: the one `restore` remembers, else the one
/// the user picks.
pub fn open_window_share(restore: Option<&str>) -> Result<PortalShare, ShareError> {
    let connection = Connection::session().map_err(|_| ShareError::Unavailable)?;
    open_window_share_on(connection, restore)
}

/// [`open_window_share`] on a given bus (tests use a private one).
pub fn open_window_share_on(
    connection: Connection,
    restore: Option<&str>,
) -> Result<PortalShare, ShareError> {
    if !available(&connection) {
        return Err(ShareError::Unavailable);
    }
    let proxy = Proxy::new(&connection, DEST, PATH, SCREENCAST)?;
    let session_token = token();
    let results = request(&connection, |handle_token| {
        let options = HashMap::from([
            ("handle_token", Value::from(handle_token)),
            ("session_handle_token", Value::from(session_token.as_str())),
        ]);
        proxy.call_method("CreateSession", &(options,))
    })?;
    let session = match results.get("session_handle").map(|v| &**v) {
        Some(Value::Str(path)) => OwnedObjectPath::try_from(path.as_str())
            .map_err(|e| ShareError::Failed(e.to_string()))?,
        Some(Value::ObjectPath(path)) => OwnedObjectPath::from(path.clone()),
        _ => return Err(ShareError::Failed("no session handle".into())),
    };
    // from here on the session closes with the share (or on an error)
    let mut share = PortalShare {
        connection: connection.clone(),
        session,
        node_id: 0,
        remote: None,
        size: None,
        restore_token: None,
    };
    let session_path: ObjectPath<'_> = share.session.as_ref();
    let cursor_modes = proxy
        .get_property::<u32>("AvailableCursorModes")
        .unwrap_or(0);
    let version = proxy.get_property::<u32>("version").unwrap_or(0);
    request(&connection, |handle_token| {
        let mut options = source_options(version, cursor_modes, restore);
        options.insert("handle_token", Value::from(handle_token));
        proxy.call_method("SelectSources", &(&session_path, options))
    })?;
    let started = request(&connection, |handle_token| {
        let options = HashMap::from([("handle_token", Value::from(handle_token))]);
        proxy.call_method("Start", &(&session_path, "", options))
    })?;
    let (node_id, size) = first_stream(&started).ok_or(ShareError::Cancelled)?;
    share.node_id = node_id;
    share.size = size;
    share.restore_token = restore_token(&started);
    let options: HashMap<&str, Value<'_>> = HashMap::new();
    let reply = proxy.call_method("OpenPipeWireRemote", &(&session_path, options))?;
    let fd: zbus::zvariant::OwnedFd = reply.body().deserialize()?;
    share.remote = Some(fd.into());
    Ok(share)
}

/// A unique token for request and session handles.
pub(super) fn token() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "hydra_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// The Request path a call with `token` answers on.
fn request_path(connection: &Connection, token: &str) -> Result<String, ShareError> {
    let sender = connection
        .unique_name()
        .ok_or_else(|| ShareError::Failed("no unique name".into()))?
        .trim_start_matches(':')
        .replace('.', "_");
    Ok(format!("{PATH}/request/{sender}/{token}"))
}

/// Make one portal call and wait for its Response: 0 is success, 1 the
/// user cancelled, 2 anything else.
pub(super) fn request(
    connection: &Connection,
    call: impl FnOnce(&str) -> zbus::Result<zbus::Message>,
) -> Result<HashMap<String, OwnedValue>, ShareError> {
    let handle_token = token();
    let path = request_path(connection, &handle_token)?;
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.portal.Request")?
        .member("Response")?
        .path(path.as_str())?
        .build();
    let mut responses = MessageIterator::for_match_rule(rule, connection, Some(4))?;
    call(&handle_token)?;
    let message = responses
        .next()
        .ok_or_else(|| ShareError::Failed("the portal closed".into()))??;
    let (response, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize()?;
    match response {
        0 => Ok(results),
        _ => Err(ShareError::Cancelled),
    }
}

/// SelectSources' options.
fn source_options<'a>(
    version: u32,
    cursor_modes: u32,
    restore: Option<&'a str>,
) -> HashMap<&'static str, Value<'a>> {
    let mut options = HashMap::from([
        ("types", Value::from(SOURCE_WINDOW)),
        ("multiple", Value::from(false)),
    ]);
    if cursor_modes & CURSOR_HIDDEN != 0 {
        options.insert("cursor_mode", Value::from(CURSOR_HIDDEN));
    }
    if version >= PERSIST_VERSION {
        options.insert("persist_mode", Value::from(PERSIST_UNTIL_REVOKED));
        if let Some(token) = restore {
            options.insert("restore_token", Value::from(token));
        }
    }
    options
}

/// Start's `restore_token`.
fn restore_token(results: &HashMap<String, OwnedValue>) -> Option<String> {
    match &**results.get("restore_token")? {
        Value::Str(token) => Some(token.as_str().to_string()),
        _ => None,
    }
}

/// Start's `streams`: a(ua{sv}), the first one's node id and size.
fn first_stream(results: &HashMap<String, OwnedValue>) -> Option<(u32, Option<(i32, i32)>)> {
    let Value::Array(streams) = &**results.get("streams")? else {
        return None;
    };
    let Value::Structure(stream) = streams.iter().next()? else {
        return None;
    };
    let fields = stream.fields();
    let Value::U32(node_id) = fields.first()? else {
        return None;
    };
    let size = match fields.get(1) {
        Some(Value::Dict(properties)) => properties.get::<&str, (i32, i32)>(&"size").ok().flatten(),
        _ => None,
    };
    Some((*node_id, size))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_the_portal_to_remember_the_window() {
        let options = source_options(4, CURSOR_HIDDEN, None);
        assert_eq!(options.get("persist_mode"), Some(&Value::from(2u32)));
        assert_eq!(
            options.get("cursor_mode"),
            Some(&Value::from(CURSOR_HIDDEN))
        );
        assert!(!options.contains_key("restore_token"));
        let options = source_options(6, 0, Some("saved"));
        assert_eq!(options.get("restore_token"), Some(&Value::from("saved")));
        assert!(!options.contains_key("cursor_mode"));
    }

    #[test]
    fn an_old_portal_is_not_asked_to_remember() {
        let options = source_options(3, 0, Some("saved"));
        assert!(!options.contains_key("persist_mode"));
        assert!(!options.contains_key("restore_token"));
        assert_eq!(options.get("types"), Some(&Value::from(SOURCE_WINDOW)));
    }

    #[test]
    fn reads_the_token_start_returns() {
        let value = OwnedValue::try_from(Value::from("next")).unwrap();
        let results = HashMap::from([("restore_token".to_string(), value)]);
        assert_eq!(restore_token(&results), Some("next".to_string()));
        assert_eq!(restore_token(&HashMap::new()), None);
    }
}

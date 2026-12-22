//! Optional Google Tasks and Calendar sync. No token or client secret ever crosses to the UI,
//! so none of these types holds one.

use serde::{Deserialize, Serialize};

/// The parts of Google the user can allow separately.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GoogleParts {
    pub tasks: bool,
    pub calendar: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleAccount {
    pub email: String,
    /// What the user asked for when signing in.
    pub wanted: GoogleParts,
    /// What Google allowed, which can be less.
    pub granted: GoogleParts,
    /// There is no usable keyring: the sign-in is forgotten when NoteDeck closes.
    pub session_only: bool,
    /// Google no longer accepts the sign-in (or it is gone): sign in again. Data is kept.
    pub needs_reconnect: bool,
    /// The OAuth client of the sign-in (not a secret).
    pub client_id: String,
    /// That client is NoteDeck's own.
    pub uses_builtin: bool,
}

/// What `google_status` returns; `google-changed` says to ask again.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleStatus {
    /// This build has NoteDeck's own OAuth client.
    pub builtin_client: bool,
    /// The user's own client ID ("": none).
    pub own_client_id: String,
    pub own_secret_saved: bool,
    /// There is no usable keyring: the saved secret is forgotten when NoteDeck closes.
    pub own_secret_session_only: bool,
    /// A sign-in is waiting for the browser.
    pub connecting: bool,
    /// The stored data is damaged or from a newer NoteDeck; it can only be removed.
    pub unreadable: bool,
    pub account: Option<GoogleAccount>,
    /// Why the last sign-in failed, or why Google can't be used at all.
    pub error: Option<String>,
}

/// What `google_disconnect` returns. The local data is gone either way.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct GoogleDisconnected {
    /// Something the user still has to do by hand.
    pub warning: Option<String>,
}

//! June sync: Steno's second mode, next to local mode (plan
//! `.plans/2026-12-11-june-sync.md`; the contract is June's plan
//! `.plans/2026-12-11-inbox-log-steno-sync.md` in the June repository).
//!
//! Signed in with a June account ([`auth`], [`loopback`], [`session`]),
//! Steno sends each finished meeting to June as text and keeps it there in
//! step: revisions, deletions both ways, and voice profiles the user
//! confirmed consent for ([`engine`], [`destination`]). Nothing in Steno's
//! core depends on this crate, and without a sign-in it makes no call to
//! June.
//!
//! Network paths this crate opens, all only after the user signed in:
//! `WorkOS`'s token endpoint ([`auth::WorkosTokenEndpoint`]), June's Convex
//! deployment over the Convex sync protocol ([`transport::ConvexTransport`]),
//! and the sign-in's loopback listener on `127.0.0.1`
//! ([`loopback::Loopback`]). Audio never leaves the computer: the meeting
//! June receives has no audio and no local paths ([`wire`]).

pub mod auth;
pub mod config;
pub mod destination;
pub mod engine;
pub mod local;
pub mod loopback;
pub mod session;
pub mod state;
pub mod sync;
pub mod transport;
pub mod wire;

#[cfg(any(test, feature = "testing"))]
pub mod testing;

pub use auth::{AuthError, SignInMethod};
pub use config::JuneEndpoints;
pub use destination::JuneDestination;
pub use engine::{Link, SyncStatus};
pub use sync::{JuneStatus, JuneSync, VoiceProfileRow};
pub use transport::{Account, CallError, JuneApi};
pub use wire::{ConsentKind, STATEMENT_VERSION};

/// The receipt's `rendererVersion` for a June delivery: the wire shape's
/// version, moved when the meeting's shape on the wire changes.
pub const WIRE_VERSION: i64 = 1;

/// `steno@<version>`: the HTTP user agent and the Convex client id.
#[must_use]
pub fn user_agent() -> String {
    format!("steno@{}", env!("CARGO_PKG_VERSION"))
}

/// Installs rustls's `ring` provider once per process: the Convex
/// client's WebSocket and the token requests both build their TLS config
/// from the process default, as `steno-llm` does.
pub fn install_crypto_provider() {
    static PROVIDER: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    PROVIDER.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// A `reqwest::ClientBuilder` with the provider installed.
pub(crate) fn http_client_builder() -> reqwest::ClientBuilder {
    install_crypto_provider();
    reqwest::Client::builder()
}

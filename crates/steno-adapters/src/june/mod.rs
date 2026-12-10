//! The June destination (spike, `artifacts/june-destination-spike.md`): a
//! finished meeting's text, never its audio, sent to June's ingest endpoint
//! over HTTPS with a bearer token. [`wire`] builds the request body,
//! [`destination`] sends it and maps the answer to a receipt.

mod destination;
pub mod wire;

pub use destination::{JuneDestination, JuneError, RetryPolicy};
pub use wire::{WIRE_VERSION, WireBody, producer, wire_body, wire_export};

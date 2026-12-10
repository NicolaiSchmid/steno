//! Steno's destinations and the meeting export: pure renderers
//! ([`rendering`]), the folder layout and slugs ([`naming`]), the Obsidian
//! vault destination ([`obsidian`]), the June destination ([`june`], a
//! spike), the delivery coordinator and ledger ([`runtime`]), and atomic
//! file writes ([`fs`]). Only [`june`] opens a network connection, and only
//! when the user configured it; it sends text, never audio.

pub mod fs;
pub mod june;
pub mod naming;
pub mod obsidian;
pub mod rendering;
pub mod runtime;

pub use june::{JuneDestination, JuneError};
pub use obsidian::{ObsidianError, ObsidianFolderDestination};
pub use rendering::{ArtifactRenderer, LinkStyle, RenderOptions};
pub use runtime::DeliveryCoordinator;

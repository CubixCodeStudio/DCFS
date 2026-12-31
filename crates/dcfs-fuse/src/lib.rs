//! DCFS FUSE filesystem implementation.
//!
//! This crate provides the client abstraction, handle management, and errno mapping
//! for mounting a DCFS backend as a local filesystem.

pub mod blockcache;
pub mod client;
pub mod errno;
pub mod fake_client;
pub mod handle;
pub mod service;
pub mod writelog;

#[cfg(target_os = "linux")]
pub mod fs;

pub use blockcache::{BlockCache, Mode, BLOCK_SIZE};
pub use client::{ClientError, HttpClient, ServerClient};
pub use errno::to_errno;
pub use handle::HandleTable;
pub use service::{Attr, DirEntry, Fs, FsStats, ROOT_INO};
pub use writelog::WriteLog;

#[cfg(target_os = "linux")]
pub use fs::DiscordFs;

/// How long the kernel may cache what we tell it.
///
/// The kernel treats an attribute reply as authoritative and shrinks its own
/// idea of a file to match, then trusts that until this expires. Writes are
/// buffered on this side, so a reply that lagged them made a freshly copied
/// file read back truncated, with no error anywhere. The service guards
/// against that by never reporting a size below the writes it has accepted;
/// without that guard this has to be zero.
///
/// It is short because another client can commit a new version at any time,
/// and `fuser` uses one value for both the name lookup and the attributes it
/// carries.
pub const DEFAULT_ATTR_TTL: std::time::Duration = std::time::Duration::from_secs(1);

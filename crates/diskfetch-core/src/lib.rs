//! Everything DiskFetch does that isn't drawing a menu.
pub mod db;
pub mod http;
pub mod install;
pub mod launch;
pub mod memory;
pub mod mount;
pub mod names;
pub mod progress;
pub mod resize;
pub mod sources;
pub mod speed;
pub mod state;
pub mod storage;

/// Marker error for a user cancelling, so callers can tell it from a failure.
#[derive(Debug)]
pub struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cancelled")
    }
}
impl std::error::Error for Cancelled {}

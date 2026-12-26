//! Isolated append-only log and deployment file access.
mod protection;
#[cfg(windows)]
pub use protection::check_installation;
pub use protection::{harden_identity, read_config};

#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("AUDIT_UNAVAILABLE")]
pub struct Unavailable;
impl From<std::io::Error> for Unavailable {
    fn from(_: std::io::Error) -> Self {
        Self
    }
}
pub type Result<T> = std::result::Result<T, Unavailable>;

mod audit;
mod config;
mod formatter;
mod rotation;
pub use audit::*;
pub use config::*;
pub use formatter::{Event, Metrics, Record, Status};

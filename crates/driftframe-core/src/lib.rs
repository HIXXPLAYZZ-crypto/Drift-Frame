//! Shared cross-platform core for Driftframe (Windows, macOS, Linux).
//!
//! Contains only OS-independent logic:
//! - Settings and recent-library persistence (`config`)
//! - Strict local video path validation (`paths`)
//! - Foreground/lock/manual-pause & idle memory-release policy (`policy`)
//! - Shared serializable status/metrics/probe DTOs (`types`)
//! - Loopback-only `/api/v1/*` REST control server with Bearer auth (`api`)
//! - Platform adapter traits & capability reporting (`platform`)

pub mod api;
pub mod config;
pub mod paths;
pub mod platform;
pub mod policy;
pub mod types;

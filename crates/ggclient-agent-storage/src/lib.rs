//! Local SQLite state, migrations and protected credential storage for GGClient Agent.

pub mod migrations;
pub mod protector;
pub mod store;

pub use migrations::CURRENT_SCHEMA_VERSION;
#[cfg(any(test, feature = "dev-secret-file"))]
pub use protector::DevFallbackProtector;
pub use protector::{SecretProtector, APP_ENTROPY};
pub use store::*;

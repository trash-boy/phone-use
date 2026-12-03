// Utility modules for higher-level operations built on top of services

// on wasm32 (no file system) only the in-memory variants (`install_bytes*`, `upgrade_bytes*`) and the helpers
#[cfg(all(feature = "afc", feature = "installation_proxy"))]
pub mod installation;

pub mod plist;

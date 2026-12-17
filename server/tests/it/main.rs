//! Consolidated integration test suite for `zutalk-server`.

#[path = "../common/mod.rs"]
pub mod common;

#[path = "../auth.rs"]
mod auth;
#[path = "../cities.rs"]
mod cities;
#[path = "../claims.rs"]
mod claims;
#[path = "../grants.rs"]
mod grants;
#[path = "../leases.rs"]
mod leases;
#[path = "../log.rs"]
mod log;
#[path = "../quota.rs"]
mod quota;
#[path = "../relay.rs"]
mod relay;
#[path = "../rooms.rs"]
mod rooms;

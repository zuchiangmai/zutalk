//! Consolidated integration test suite for `zutalk-server`.

#[path = "../common/mod.rs"]
pub mod common;

#[path = "../alerts.rs"]
mod alerts;
#[path = "../auth.rs"]
mod auth;
#[path = "../cities.rs"]
mod cities;
#[path = "../claims.rs"]
mod claims;
#[path = "../feedback.rs"]
mod feedback;
#[path = "../grants.rs"]
mod grants;
#[path = "../leases.rs"]
mod leases;
#[path = "../log.rs"]
mod log;
#[path = "../ops.rs"]
mod ops;
#[path = "../quota.rs"]
mod quota;
#[path = "../relay.rs"]
mod relay;
#[path = "../rooms.rs"]
mod rooms;
#[path = "../telemetry.rs"]
mod telemetry;

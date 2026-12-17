//! Consolidated integration test suite for the `zu` protocol kernel.

#[path = "../common/mod.rs"]
pub mod common;
#[path = "../oplog/mod.rs"]
pub mod oplog;

#[path = "../auth.rs"]
mod auth;
#[path = "../blob.rs"]
mod blob;
#[path = "../cid.rs"]
mod cid;
#[path = "../city.rs"]
mod city;
#[path = "../did.rs"]
mod did;
#[path = "../key.rs"]
mod key;
#[path = "../login.rs"]
mod login;
#[path = "../model.rs"]
mod model;
#[path = "../pack.rs"]
mod pack;
#[path = "../path.rs"]
mod path;
#[path = "../query.rs"]
mod query;
#[path = "../record.rs"]
mod record;

//! What leaves the device: a room's slot, filing to a city, an export. Background (L4,
//! minutes) or a query (L3, ≤ 100 ms); none of it holds back the live path.

pub mod audio;
pub mod city;
pub mod export;
pub mod host;
pub mod venue;

//! Disposable local projections (L3, <= 100 ms): SQLite index, chunked transcripts, diffs, and
//! queries (`P2.md` §3.1, §3.4–§3.6).

pub mod dates;
pub mod index;
pub mod listen;
pub mod overview;
pub mod query;
pub mod transcript;

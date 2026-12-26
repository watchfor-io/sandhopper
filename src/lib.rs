//! sandhopper, the sandbox agent of `WatchFor`.
//!
//! It lives inside a sandbox, next to code nobody trusts, and tells `WatchFor` how
//! that sandbox is doing. `docs/protocol.md` says what goes over the wire and
//! `docs/design.md` why it is built this way.
#![cfg_attr(
    test,
    allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::float_cmp, clippy::missing_panics_doc, missing_docs)
)]

pub mod agent;
pub mod check;
pub mod cli;
pub mod climb;
pub mod collect;
pub mod files;
pub mod http;
pub mod identity;
pub mod json;
pub mod keeper;
pub mod kernel;
pub mod limits;
pub mod lock;
pub mod net;
pub mod post;
pub mod provider;
pub mod reach;
pub mod report;
pub mod run;
pub mod sample;
pub mod settings;
pub mod speed;
pub mod sys;
#[cfg(test)]
pub mod testing;
pub mod text;
pub mod token;
pub mod trust;
pub mod ui;
pub mod wake;

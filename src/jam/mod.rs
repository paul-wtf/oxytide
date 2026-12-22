//! Jams: listening together. One room, one queue, everyone in it hears the same song at the same
//! spot. See docs/superpowers/specs/2026-12-22-jam-design.md.
// The app takes this up step by step; until then parts are unused.
#![allow(dead_code, reason = "wired into the app in a later step")]

pub mod code;
pub mod seal;
pub mod clock;
pub mod room;
pub mod follow;
pub mod lan;
pub mod session;

#[allow(unused_imports, reason = "the app takes these up in a later step")]
pub use session::{Jam, JamCmd, JamEv, Start, Where};

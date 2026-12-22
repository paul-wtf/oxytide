//! Jams: listening together. One room, one queue, everyone in it hears the same song at the same
//! spot. See docs/superpowers/specs/2026-12-22-jam-design.md.

pub mod code;
pub mod seal;
pub mod clock;
pub mod room;
pub mod follow;
pub mod lan;
pub mod direct;
pub mod session;

pub use session::{Jam, JamCmd, JamEv, Start, Where};

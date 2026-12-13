#![cfg_attr(not(test), no_std)]
#![warn(clippy::wildcard_enum_match_arm)]

extern crate alloc;

pub mod authority;
pub mod diag;
pub mod exit;
pub mod gate;
pub mod hygiene;
pub mod primitives;
pub mod record;
pub mod review;
pub mod tally;

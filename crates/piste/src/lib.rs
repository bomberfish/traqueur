//! A tracker module replayer in safe Rust: ProTracker MOD, Scream Tracker 3
//! S3M, FastTracker 2 XM and Impulse Tracker IT.
//!
//! [`Song::load`] parses a file; a [`Player`] renders it, along with each
//! channel's own signal for oscilloscopes.
#![forbid(unsafe_code)]

/// The README's code, compiled with the tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct Readme;

#[cfg(feature = "export-pure")]
pub mod export;
pub mod load;
pub mod midi;
pub mod mixer;
pub mod module;
mod opl2;
mod paula;
pub mod quirks;
mod player;
pub mod samples;
mod song;
pub mod synth;
mod tables;
pub mod text;
mod upsample;
mod wave;

pub use load::LoadError;
pub use mixer::Interpolation;
pub use module::{Format, Module};
pub use load::EXTENSIONS;
pub use paula::Amiga;
pub use quirks::{Quirk, Quirks};
pub use player::{Player, Sounding};
pub use song::Song;

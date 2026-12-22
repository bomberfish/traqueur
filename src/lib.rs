//! traqueur: a tracker module player built on GPUI, playing through piste.

pub mod audio;
pub mod automix;
pub mod config;
pub mod corners;
pub mod dsp;
pub mod export;
pub mod launch;
pub mod media;
pub mod oscilloscope;
pub mod playlist;
pub mod theme;
pub mod time;
pub mod track;
pub mod ui;
#[cfg(not(target_family = "wasm"))]
pub mod video;
#[cfg(target_family = "wasm")]
pub(crate) mod web;

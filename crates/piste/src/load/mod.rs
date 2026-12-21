//! Loading modules from bytes.

pub mod reader;

pub use reader::{LoadError, Result};

use crate::module::Module;

/// Parses a module, trying each format in turn.
pub fn load(_data: &[u8]) -> Result<Module> {
    Err(LoadError::NotThisFormat)
}

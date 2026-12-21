//! Loading modules from bytes.

pub mod amiga;
pub mod it;
pub mod reader;
pub mod s3m;
pub mod xm;

pub use reader::{LoadError, Result};

use crate::module::Module;

/// Parses a module, trying each format in turn. Formats with a signature
/// are tried first; MOD, which may have none, is last.
pub fn load(data: &[u8]) -> Result<Module> {
    let loaders: [fn(&[u8]) -> Result<Module>; 4] = [it::load, xm::load, s3m::load, amiga::load];
    for loader in loaders {
        match loader(data) {
            Err(LoadError::NotThisFormat) => continue,
            result => return result,
        }
    }
    Err(LoadError::NotThisFormat)
}

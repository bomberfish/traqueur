//! Loading modules from bytes.

pub mod amiga;
pub mod it;
pub mod reader;
pub mod s3m;
pub mod xm;

pub use reader::{LoadError, Result};

use crate::module::{Format, Module};
use crate::quirks::{Quirk, Quirks};

/// The quirks of a file ModPlug Tracker made: it wrote XM and IT files
/// but played them its own way, with none of FastTracker's or Impulse
/// Tracker's habits, and louder.
pub(crate) fn modplug_quirks(format: Format) -> Quirks {
    let mut quirks = Quirks::none();
    quirks.set(Quirk::ModPlugLevels);
    quirks.set(Quirk::OneLoopAtATime);
    if format == Format::It {
        quirks.set(Quirk::ModPlugLoops);
        quirks.set(Quirk::ModPlugOscillators);
        quirks.set(Quirk::LoopAfterDelaySkipsRow);
        quirks.set(Quirk::ModPlugPeriods);
        quirks.set(Quirk::ModPlugPingPong);
    }
    quirks
}

/// Quirks that follow from which tracker made the file rather than from
/// anything one loader knows.
fn settle_quirks(module: &mut Module) {
    let modplug = module.tracker.starts_with("ModPlug Tracker") && matches!(module.format, Format::Xm | Format::It);
    if modplug {
        module.quirks = modplug_quirks(module.format);
    }
}

/// Parses a module, trying each format in turn. Formats with a signature
/// are tried first; MOD, which may have none, is last.
pub fn load(data: &[u8]) -> Result<Module> {
    let loaders: [fn(&[u8]) -> Result<Module>; 4] = [it::load, xm::load, s3m::load, amiga::load];
    for loader in loaders {
        match loader(data) {
            Err(LoadError::NotThisFormat) => continue,
            Ok(mut module) => {
                settle_quirks(&mut module);
                return Ok(module);
            }
            result => return result,
        }
    }
    Err(LoadError::NotThisFormat)
}

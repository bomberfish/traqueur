//! Loading modules from bytes.

pub mod amf;
pub mod amiga;
mod amigakit;
pub mod dbm;
pub mod digi;
pub mod dmf;
pub mod dtm;
pub mod ice;
pub mod okt;
pub mod pt36;
pub mod sfx;
mod startrekker;
mod chunk;
mod common;
pub mod composer669;
pub mod dsm;
pub mod dsym;
pub mod far;
pub mod fc;
pub mod gdm;
pub mod imf;
pub mod mtm;
pub mod ptm;
pub mod stm;
pub mod ult;
pub mod unpack;
mod fxconv;
pub mod ims;
mod inflate;
pub mod it;
pub mod j2b;
pub mod mdl;
pub mod mo3;
pub mod med;
pub mod medold;
pub mod psm;
pub mod reader;
pub mod rtm;
pub mod s3m;
pub mod xm;

pub use reader::{LoadError, Result};
pub use startrekker::COMPANIONS;
pub(crate) use startrekker::{NOISES, WAVE};

use crate::module::{Cell, Format, Module, ORDER_SKIP, Pattern};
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
    // A format that borrows another's rules does not borrow its tracker's
    // accidents: only real MOD files get ProTracker's, and so on.
    let native = match module.format {
        Format::Mod => "mod",
        Format::S3m => "s3m",
        Format::Xm => "xm",
        Format::It => "it",
    };
    // (MO3 is a wrapping, not a format: what is inside keeps its ways.)
    if module.type_name != native && module.type_name != "mo3" && !module.in_fasttracker() {
        module.quirks = Quirks::none();
    }
}

/// File name extensions (and, in the Amiga's habit, prefixes) of the files
/// this crate loads, lower case. A convenience for file pickers: loading
/// itself goes by content, never by name.
pub const EXTENSIONS: &[&str] = &[
    // The four formats the rule families are named for, and their kin.
    "mod", "nst", "m15", "stk", "wow", "pt36", "ice", "st26", "s3m", "xm", "it", "mo3",
    // Amiga trackers.
    "med", "mmd0", "mmd1", "mmd2", "mmd3", "okt", "okta", "dbm", "dtm", "digi", "sfx", "sfx2", "dsym", "ims",
    "fc", "fc13", "fc14", "smod",
    // PC trackers.
    "669", "amf", "dmf", "dsm", "far", "gdm", "imf", "j2b", "mdl", "mtm", "psm", "ptm", "rtm", "stm", "stx", "ult",
    // Packed and wrapped.
    "umx", "mdz", "s3z", "xmz", "itz",
];

/// How many containers deep a module may sit: a packed file inside a
/// package, say.
const MAX_NESTING: usize = 2;

/// Parses a module. A packed file or container (PowerPacker, XPK, MMCMP,
/// Unreal package, gzip) is unwrapped first; then each format is tried in
/// turn.
pub fn load(data: &[u8]) -> Result<Module> {
    load_nested(data, MAX_NESTING)
}

fn load_nested(data: &[u8], nesting_left: usize) -> Result<Module> {
    if nesting_left > 0 {
        match unpack::try_unpack(data) {
            Ok(unpacked) => return load_nested(&unpacked, nesting_left - 1),
            Err(LoadError::NotThisFormat) => {}
            // It has a packer's signature but does not unpack. Should a
            // module merely look like one, it still loads as itself.
            Err(error) => {
                return match load_plain(data) {
                    Err(LoadError::NotThisFormat) => Err(error),
                    result => result,
                };
            }
        }
    }
    load_plain(data)
}

/// Gives the orders that name a pattern the file lacks an empty one, which is
/// what their trackers play there.
fn add_missing_patterns(module: &mut Module) {
    let last = module.orders.iter().filter(|&&order| order < ORDER_SKIP).max().map_or(0, |&order| order as usize);
    for _ in module.patterns.len()..=last.min(255) {
        module.patterns.push(Pattern { rows: 64, cells: vec![Cell::default(); 64 * module.channels] });
    }
}

/// Tries each format loader. Formats with a signature are tried first;
/// MOD, which may have none, is last.
fn load_plain(data: &[u8]) -> Result<Module> {
    let loaders: &[fn(&[u8]) -> Result<Module>] = &[
        it::load,
        xm::load,
        s3m::load,
        mo3::load,
        mdl::load,
        psm::load,
        rtm::load,
        j2b::load,
        dsym::load,
        far::load,
        ult::load,
        mtm::load,
        dmf::load,
        ptm::load,
        gdm::load,
        dsm::load,
        imf::load,
        amf::load,
        med::load,
        okt::load,
        dbm::load,
        dtm::load,
        digi::load,
        pt36::load,
        fc::load,
        stm::load_stx,
        stm::load,
        // No signature from here on: recognised by their headers making sense.
        ice::load,
        sfx::load,
        composer669::load,
        ims::load,
        amiga::load,
    ];
    for loader in loaders {
        match loader(data) {
            Err(LoadError::NotThisFormat) => continue,
            Ok(mut module) => {
                settle_quirks(&mut module);
                if crate::player::plays_missing_patterns(&module) {
                    add_missing_patterns(&mut module);
                }
                return Ok(module);
            }
            result => return result,
        }
    }
    Err(LoadError::NotThisFormat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_patterns_are_empty_or_passed_over() {
        let length = |tracker: &str| {
            let mut module = Module::new(Format::Xm);
            module.tracker = tracker.to_string();
            module.channels = 1;
            module.channel_settings = vec![Default::default()];
            module.patterns = vec![Pattern { rows: 64, cells: vec![Cell::default(); 64] }];
            module.orders = vec![0, 3, 0];
            if crate::player::plays_missing_patterns(&module) {
                add_missing_patterns(&mut module);
            }
            module.patterns.len()
        };
        assert_eq!(length("FastTracker v2.00"), 4);
        assert_eq!(length("OpenMPT 1.31"), 1);
    }
}

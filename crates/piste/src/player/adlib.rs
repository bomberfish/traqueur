//! Scream Tracker's AdLib driver: how its nine melody channels become
//! OPL2 register writes. After st3play's port of Scream Tracker 3.21's
//! own driver.

use crate::opl2::Opl2;

/// The operator offsets of the nine melody channels.
const OPERATORS: [u8; 9] = [0, 1, 2, 8, 9, 10, 16, 17, 18];
/// What every channel is set to at the start: both operators silent.
const SILENT: [u8; 12] = [0, 0, 63, 63, 0, 0, 0, 0, 0, 0, 0, 0];
/// The clock Scream Tracker's periods divide.
const PERIOD_CLOCK: u32 = 14_317_056;

/// What a channel will do at the next update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Retrigger {
    #[default]
    None,
    /// Key the note off and on again: a new note.
    Note,
    /// Key it off and leave it: a note-off, or a period of nothing.
    Off,
}

#[derive(Clone, Copy, Debug, Default)]
struct Channel {
    /// The instrument whose settings the channel holds.
    instrument: Option<usize>,
    retrigger: Retrigger,
    /// The volume is to be written out at the next update.
    volume_due: bool,
    /// The last frequency worked out, kept through a period of nothing.
    hertz: u32,
    /// A frequency is to be written out at the next update.
    pitch_due: bool,
}

/// The OPL2 chip and Scream Tracker's driver for it.
pub(crate) struct Adlib {
    opl: Opl2,
    /// What each register was last set to: the driver writes only changes.
    registers: [u8; 256],
    channels: [Channel; 9],
    /// Some AdLib channel has had a note, instrument or volume: from then
    /// on the samples are mixed lower to make room.
    pub used: bool,
    /// The driver's first update has been made.
    primed: bool,
}

impl Adlib {
    pub fn new(rate: u32) -> Adlib {
        let mut adlib = Adlib { opl: Opl2::new(rate), registers: [0xFC; 256], channels: [Channel::default(); 9], used: false, primed: false };
        adlib.write(0x01, 0x20);
        adlib.write(0x08, 0x00);
        adlib.write(0xBD, 0x00);
        for channel in 0..9 {
            adlib.load(channel, &SILENT);
            adlib.write_note(channel, 0);
        }
        adlib
    }

    /// Renders at another rate from now on.
    pub fn set_rate(&mut self, rate: u32) {
        self.opl.set_output_rate(rate);
    }

    fn write(&mut self, register: u8, value: u8) {
        if self.registers[register as usize] != value {
            self.registers[register as usize] = value;
            self.opl.write(register, value);
        }
    }

    fn write_note(&mut self, channel: usize, note: u16) {
        self.write(0xA0 + channel as u8, note as u8);
        self.write(0xB0 + channel as u8, (note >> 8) as u8);
    }

    /// Sets a channel's operators from an instrument's twelve bytes.
    fn load(&mut self, channel: usize, settings: &[u8; 12]) {
        let mut register = 0x20 + OPERATORS[channel];
        for pair in settings[..8].chunks(2) {
            self.write(register, pair[0]);
            self.write(register + 3, pair[1]);
            register += 32;
        }
        self.write(0xE0 + OPERATORS[channel], settings[8]);
        self.write(0xE3 + OPERATORS[channel], settings[9]);
        self.write(0xC0 + channel as u8, settings[10]);
    }

    /// An instrument number on the channel: `settings` are its OPL2
    /// settings, or `None` for an instrument that is not an AdLib one.
    /// Returns whether a note beside it may play.
    pub fn instrument(&mut self, channel: usize, index: usize, settings: Option<&[u8; 12]>) -> bool {
        self.used = true;
        let state = &mut self.channels[channel];
        state.volume_due = true;
        let Some(settings) = settings else {
            state.instrument = None;
            return false;
        };
        if state.instrument != Some(index) {
            state.instrument = Some(index);
            self.load(channel, settings);
        }
        true
    }

    /// A new note on the channel.
    pub fn note(&mut self, channel: usize) {
        self.used = true;
        self.channels[channel].retrigger = Retrigger::Note;
    }

    /// The volume is to be written out again (a volume or a slide).
    pub fn volume_changed(&mut self, channel: usize) {
        self.channels[channel].volume_due = true;
    }

    /// The tick's update: the channel's period (0 for nothing, which keys
    /// the note off) and volume, 0..=63, out to the chip.
    pub fn update(&mut self, channel: usize, period: u32, volume: u8, settings: Option<&[u8; 12]>) {
        self.pitch(channel, period);
        self.flush(channel, volume, settings);
        self.channels[channel].volume_due = false;
    }

    /// Something was in the channel's cell, which brings the chip in.
    pub fn touch(&mut self) {
        self.used = true;
    }

    /// The channel's period is set, or set again: it goes to the chip at the
    /// next update.
    pub fn pitch(&mut self, channel: usize, period: u32) {
        let state = &mut self.channels[channel];
        state.pitch_due = true;
        if period == 0 {
            state.retrigger = Retrigger::Off;
        } else {
            state.hertz = PERIOD_CLOCK / period.min(0xFFFF);
        }
    }

    /// Writes out what has been set since the last update. (The volume, once
    /// it has been set at all, goes out every time.)
    pub fn flush(&mut self, channel: usize, volume: u8, settings: Option<&[u8; 12]>) {
        if !self.primed {
            // The first update writes every channel out, those with no
            // note yet at nothing: keyed on, at frequency zero.
            self.primed = true;
            for other in 0..9 {
                if !self.channels[other].pitch_due && self.channels[other].hertz == 0 {
                    self.write_note(other, 0x2000);
                }
            }
        }
        let mut state = self.channels[channel];
        // Block and frequency number: the frequency doubled, halved until
        // it fits, the halvings the block.
        let mut hertz = state.hertz << 1;
        let mut block = 0u16;
        while hertz >= 3125 {
            block += 1;
            hertz >>= 1;
        }
        let note = ((block << 2 | 32) << 8) | ((hertz << 10) / 3125) as u16;
        if std::mem::take(&mut state.pitch_due) {
            if state.retrigger != Retrigger::None {
                self.write_note(channel, note & 0xDFFF);
            }
            if state.retrigger != Retrigger::Off {
                self.write_note(channel, note);
            }
        }
        state.retrigger = Retrigger::None;

        if state.volume_due {
            if let (Some(settings), Some(_)) = (settings, state.instrument) {
                let operator = OPERATORS[channel];
                // In additive mode the modulator is heard too, and scaled.
                if settings[10] & 1 != 0 {
                    self.write(0x40 + operator, scaled(settings[2], volume));
                }
                self.write(0x43 + operator, scaled(settings[3], volume));
            }
        }
        self.channels[channel] = state;
    }

    /// Which instrument's settings the channel holds.
    pub fn instrument_of(&self, channel: usize) -> Option<usize> {
        self.channels[channel].instrument
    }

    /// Silences a channel, or lets it be heard again.
    pub fn mute(&mut self, channel: usize, muted: bool) {
        self.opl.mute(channel, muted);
    }

    /// Adds the chip's output to the buffers.
    pub fn render(&mut self, left: &mut [f32], right: &mut [f32]) {
        self.opl.render(left, right);
    }
}

/// An operator's attenuation byte with the channel's volume applied: its
/// level, 63 down to 0, scaled by the volume, keeping the scaling bits.
fn scaled(setting: u8, volume: u8) -> u8 {
    let mut level = 63 - (setting & 63);
    if volume < 63 {
        let volume = if volume != 0 { volume + 1 } else { 0 };
        level = ((level as u16 * volume as u16) >> 6) as u8;
    }
    (63 - level) | (setting & 0xC0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_scales_the_operator_level() {
        assert_eq!(scaled(0x00, 63), 0x00);
        assert_eq!(scaled(0x40 | 10, 63), 0x40 | 10);
        // Level 63 at volume 31: (63 * 32) >> 6 = 31, so attenuation 32.
        assert_eq!(scaled(0, 31), 32);
        assert_eq!(scaled(0x80, 0), 0x80 | 63);
    }

    #[test]
    fn notes_become_block_and_frequency_number() {
        let mut adlib = Adlib::new(48_000);
        adlib.note(0);
        // Period 1712 is 8363 Hz (C-4 at the default speed).
        adlib.update(0, 1712, 63, None);
        let hertz = PERIOD_CLOCK / 1712;
        let (low, high) = (adlib.registers[0xA0], adlib.registers[0xB0]);
        let block = (high >> 2) & 7;
        let number = (high as u32 & 3) << 8 | low as u32;
        assert!(high & 0x20 != 0, "keyed on");
        // The chip sounds fnum * 49716 / 2^(20 - block) Hz: for a sample
        // rate of 8363 Hz, middle C, about a 32nd of it.
        let heard = number as f64 * 49_716.0 / (1u32 << (20 - block)) as f64;
        let wanted = hertz as f64 / 32.0;
        assert!((heard - wanted).abs() / wanted < 0.01, "{heard} against {wanted}");
        adlib.update(0, 0, 63, None);
        assert!(adlib.registers[0xB0] & 0x20 == 0, "keyed off");
    }
}

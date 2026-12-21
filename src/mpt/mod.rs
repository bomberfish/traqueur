//! Safe wrapper around libopenmpt's `openmpt_module_ext`.

mod ffi;

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;

/// Number of characters libopenmpt uses for a fully formatted pattern cell
/// (`"C-5 01v64 A0F"`: note, instrument, volume column, effect column).
pub const CELL_WIDTH: usize = 13;

/// Whether this build of libopenmpt can record each channel's signal (the
/// bundled, patched copy can; a system library cannot).
pub const CHANNEL_TAPS: bool = cfg!(feature = "vendored-libopenmpt");

/// An owned libopenmpt module.
///
/// A module is not safe to use from several threads at once, but it can be
/// moved between threads freely.
pub struct Module {
    ext: *mut ffi::openmpt_module_ext,
    raw: *mut ffi::openmpt_module,
    interactive: ffi::Interactive,
}

unsafe impl Send for Module {}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe { ffi::openmpt_module_ext_destroy(self.ext) }
    }
}

/// Takes ownership of a libopenmpt-allocated string.
unsafe fn take_string(raw: *const c_char) -> String {
    if raw.is_null() {
        return String::new();
    }
    let owned = unsafe { CStr::from_ptr(raw) }.to_string_lossy().into_owned();
    unsafe { ffi::openmpt_free_string(raw) };
    owned
}

fn cstring(text: &str) -> CString {
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

/// Interpolation filter used when resampling instruments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Interpolation {
    Default,
    Nearest,
    Linear,
    Cubic,
    Sinc,
}

impl Interpolation {
    pub const ALL: [Interpolation; 5] = [
        Interpolation::Default,
        Interpolation::Nearest,
        Interpolation::Linear,
        Interpolation::Cubic,
        Interpolation::Sinc,
    ];

    pub fn filter_length(self) -> i32 {
        match self {
            Interpolation::Default => 0,
            Interpolation::Nearest => 1,
            Interpolation::Linear => 2,
            Interpolation::Cubic => 4,
            Interpolation::Sinc => 8,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Interpolation::Default => "auto",
            Interpolation::Nearest => "none",
            Interpolation::Linear => "linear",
            Interpolation::Cubic => "cubic",
            Interpolation::Sinc => "sinc",
        }
    }
}

impl Module {
    /// Loads a module from memory. `ctls` are initial ctl key/value pairs
    /// (for example `("load.skip_samples", "1")`).
    pub fn load(data: &[u8], ctls: &[(&str, &str)]) -> Result<Module, String> {
        let owned: Vec<(CString, CString)> =
            ctls.iter().map(|(k, v)| (cstring(k), cstring(v))).collect();
        let mut raw_ctls: Vec<ffi::openmpt_module_initial_ctl> = owned
            .iter()
            .map(|(k, v)| ffi::openmpt_module_initial_ctl { ctl: k.as_ptr(), value: v.as_ptr() })
            .collect();
        raw_ctls.push(ffi::openmpt_module_initial_ctl { ctl: ptr::null(), value: ptr::null() });

        let mut error: c_int = 0;
        let mut message: *const c_char = ptr::null();
        let ext = unsafe {
            ffi::openmpt_module_ext_create_from_memory(
                data.as_ptr() as *const c_void,
                data.len(),
                Some(ffi::openmpt_log_func_silent),
                ptr::null_mut(),
                Some(ffi::openmpt_error_func_ignore),
                ptr::null_mut(),
                &mut error,
                &mut message,
                raw_ctls.as_ptr(),
            )
        };
        let message = unsafe { take_string(message) };
        if ext.is_null() {
            return Err(if message.is_empty() {
                format!("libopenmpt could not load this file (error {error})")
            } else {
                message
            });
        }

        let raw = unsafe { ffi::openmpt_module_ext_get_module(ext) };
        let mut interactive = ffi::Interactive::default();
        let id = cstring("interactive");
        unsafe {
            ffi::openmpt_module_ext_get_interface(
                ext,
                id.as_ptr(),
                &mut interactive as *mut ffi::Interactive as *mut c_void,
                std::mem::size_of::<ffi::Interactive>(),
            );
        }
        Ok(Module { ext, raw, interactive })
    }

    // --- rendering -------------------------------------------------------

    /// Renders up to `left.len()` frames. Returns the number of frames
    /// rendered; `0` means the end of the song was reached.
    pub fn read_stereo(&mut self, rate: u32, left: &mut [f32], right: &mut [f32]) -> usize {
        let count = left.len().min(right.len());
        unsafe {
            ffi::openmpt_module_read_float_stereo(
                self.raw,
                rate as i32,
                count,
                left.as_mut_ptr(),
                right.as_mut_ptr(),
            )
        }
    }

    pub fn read_mono(&mut self, rate: u32, mono: &mut [f32]) -> usize {
        unsafe {
            ffi::openmpt_module_read_float_mono(self.raw, rate as i32, mono.len(), mono.as_mut_ptr())
        }
    }

    pub fn read_interleaved_stereo(&mut self, rate: u32, interleaved: &mut [f32]) -> usize {
        unsafe {
            ffi::openmpt_module_read_interleaved_float_stereo(
                self.raw,
                rate as i32,
                interleaved.len() / 2,
                interleaved.as_mut_ptr(),
            )
        }
    }

    // --- channel taps ----------------------------------------------------

    /// Starts recording what each pattern channel adds to the mix, with
    /// room for `capacity` frames between clears. Returns the number of
    /// channels recorded, 0 when this libopenmpt cannot do it.
    pub fn tap_enable(&mut self, capacity: usize) -> usize {
        #[cfg(feature = "vendored-libopenmpt")]
        {
            unsafe { ffi::openmpt_module_tap_enable(self.raw, capacity).max(0) as usize }
        }
        #[cfg(not(feature = "vendored-libopenmpt"))]
        {
            let _ = capacity;
            0
        }
    }

    /// Forgets the recorded frames; call before each render.
    #[inline]
    pub fn tap_clear(&mut self) {
        #[cfg(feature = "vendored-libopenmpt")]
        unsafe {
            ffi::openmpt_module_tap_clear(self.raw)
        }
    }

    /// Copies the mono signal `channel` contributed since the last clear.
    /// Returns the number of frames copied.
    #[inline]
    pub fn tap_read(&mut self, channel: usize, out: &mut [f32]) -> usize {
        #[cfg(feature = "vendored-libopenmpt")]
        {
            unsafe { ffi::openmpt_module_tap_read(self.raw, channel as i32, out.as_mut_ptr(), out.len()) }
        }
        #[cfg(not(feature = "vendored-libopenmpt"))]
        {
            let _ = (channel, out);
            0
        }
    }

    // --- transport -------------------------------------------------------

    pub fn duration(&self) -> f64 {
        unsafe { ffi::openmpt_module_get_duration_seconds(self.raw) }
    }

    pub fn position_seconds(&self) -> f64 {
        unsafe { ffi::openmpt_module_get_position_seconds(self.raw) }
    }

    pub fn set_position_seconds(&mut self, seconds: f64) -> f64 {
        unsafe { ffi::openmpt_module_set_position_seconds(self.raw, seconds) }
    }

    pub fn set_position_order_row(&mut self, order: i32, row: i32) -> f64 {
        unsafe { ffi::openmpt_module_set_position_order_row(self.raw, order, row) }
    }

    pub fn time_at_position(&self, order: i32, row: i32) -> f64 {
        unsafe { ffi::openmpt_module_get_time_at_position(self.raw, order, row) }
    }

    /// `-1` repeats forever, `0` plays once.
    pub fn set_repeat_count(&mut self, count: i32) {
        unsafe { ffi::openmpt_module_set_repeat_count(self.raw, count) };
    }

    pub fn select_subsong(&mut self, subsong: i32) {
        unsafe { ffi::openmpt_module_select_subsong(self.raw, subsong) };
    }

    pub fn selected_subsong(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_selected_subsong(self.raw) }
    }

    // --- render settings -------------------------------------------------

    pub fn set_interpolation(&mut self, interpolation: Interpolation) {
        unsafe {
            ffi::openmpt_module_set_render_param(
                self.raw,
                ffi::RENDER_INTERPOLATIONFILTER_LENGTH,
                interpolation.filter_length(),
            )
        };
    }

    pub fn set_stereo_separation(&mut self, percent: i32) {
        unsafe {
            ffi::openmpt_module_set_render_param(
                self.raw,
                ffi::RENDER_STEREOSEPARATION_PERCENT,
                percent,
            )
        };
    }

    /// `-1` is libopenmpt's default, `0` disables ramping, `10` is the softest.
    pub fn set_volume_ramping(&mut self, strength: i32) {
        unsafe {
            ffi::openmpt_module_set_render_param(
                self.raw,
                ffi::RENDER_VOLUMERAMPING_STRENGTH,
                strength,
            )
        };
    }

    pub fn set_master_gain_millibel(&mut self, millibel: i32) {
        unsafe {
            ffi::openmpt_module_set_render_param(self.raw, ffi::RENDER_MASTERGAIN_MILLIBEL, millibel)
        };
    }

    pub fn ctl_set_boolean(&mut self, ctl: &str, value: bool) {
        let ctl = cstring(ctl);
        unsafe { ffi::openmpt_module_ctl_set_boolean(self.raw, ctl.as_ptr(), value as c_int) };
    }

    pub fn ctl_set_text(&mut self, ctl: &str, value: &str) {
        let ctl = cstring(ctl);
        let value = cstring(value);
        unsafe { ffi::openmpt_module_ctl_set_text(self.raw, ctl.as_ptr(), value.as_ptr()) };
    }

    // --- interactive -----------------------------------------------------

    pub fn set_tempo_factor(&mut self, factor: f64) {
        if let Some(f) = self.interactive.set_tempo_factor {
            unsafe { f(self.ext, factor) };
        }
    }

    pub fn set_pitch_factor(&mut self, factor: f64) {
        if let Some(f) = self.interactive.set_pitch_factor {
            unsafe { f(self.ext, factor) };
        }
    }

    pub fn set_channel_mute(&mut self, channel: i32, mute: bool) {
        if let Some(f) = self.interactive.set_channel_mute_status {
            unsafe { f(self.ext, channel, mute as c_int) };
        }
    }

    /// Plays a note on a free virtual channel. `instrument` is zero-based,
    /// `note` uses libopenmpt numbering (60 is middle C). Returns the channel
    /// the note is playing on.
    pub fn play_note(&mut self, instrument: i32, note: i32, volume: f64, panning: f64) -> Option<i32> {
        let f = self.interactive.play_note?;
        let channel = unsafe { f(self.ext, instrument, note, volume, panning) };
        (channel >= 0).then_some(channel)
    }

    pub fn stop_note(&mut self, channel: i32) {
        if let Some(f) = self.interactive.stop_note {
            unsafe { f(self.ext, channel) };
        }
    }

    // --- playback state --------------------------------------------------

    pub fn current_order(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_current_order(self.raw) }
    }

    pub fn current_pattern(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_current_pattern(self.raw) }
    }

    pub fn current_row(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_current_row(self.raw) }
    }

    pub fn current_speed(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_current_speed(self.raw) }
    }

    pub fn current_tempo(&self) -> f64 {
        unsafe { ffi::openmpt_module_get_current_tempo2(self.raw) }
    }

    pub fn current_bpm(&self) -> f64 {
        unsafe { ffi::openmpt_module_get_current_estimated_bpm(self.raw) }
    }

    pub fn current_playing_channels(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_current_playing_channels(self.raw) }
    }

    pub fn channel_vu(&self, channel: i32) -> [f32; 2] {
        unsafe {
            [
                ffi::openmpt_module_get_current_channel_vu_left(self.raw, channel),
                ffi::openmpt_module_get_current_channel_vu_right(self.raw, channel),
            ]
        }
    }

    // --- structure -------------------------------------------------------

    pub fn num_subsongs(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_num_subsongs(self.raw) }
    }

    pub fn num_channels(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_num_channels(self.raw) }
    }

    pub fn num_orders(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_num_orders(self.raw) }
    }

    pub fn num_patterns(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_num_patterns(self.raw) }
    }

    pub fn num_instruments(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_num_instruments(self.raw) }
    }

    pub fn num_samples(&self) -> i32 {
        unsafe { ffi::openmpt_module_get_num_samples(self.raw) }
    }

    pub fn subsong_name(&self, index: i32) -> String {
        unsafe { take_string(ffi::openmpt_module_get_subsong_name(self.raw, index)) }
    }

    pub fn channel_name(&self, index: i32) -> String {
        unsafe { take_string(ffi::openmpt_module_get_channel_name(self.raw, index)) }
    }

    pub fn instrument_name(&self, index: i32) -> String {
        unsafe { take_string(ffi::openmpt_module_get_instrument_name(self.raw, index)) }
    }

    pub fn sample_name(&self, index: i32) -> String {
        unsafe { take_string(ffi::openmpt_module_get_sample_name(self.raw, index)) }
    }

    pub fn order_pattern(&self, order: i32) -> i32 {
        unsafe { ffi::openmpt_module_get_order_pattern(self.raw, order) }
    }

    pub fn pattern_num_rows(&self, pattern: i32) -> i32 {
        unsafe { ffi::openmpt_module_get_pattern_num_rows(self.raw, pattern) }
    }

    pub fn pattern_rows_per_beat(&self, pattern: i32) -> i32 {
        unsafe { ffi::openmpt_module_get_pattern_rows_per_beat(self.raw, pattern) }
    }

    pub fn pattern_rows_per_measure(&self, pattern: i32) -> i32 {
        unsafe { ffi::openmpt_module_get_pattern_rows_per_measure(self.raw, pattern) }
    }

    /// Raw pattern command byte; `command` 0 is the note column.
    pub fn pattern_command(&self, pattern: i32, row: i32, channel: i32, command: i32) -> u8 {
        unsafe {
            ffi::openmpt_module_get_pattern_row_channel_command(
                self.raw, pattern, row, channel, command,
            )
        }
    }

    /// Formats one pattern cell as text plus a parallel string of highlight
    /// classes (see [`HighlightClass`]).
    pub fn format_cell(&self, pattern: i32, row: i32, channel: i32) -> (String, String) {
        unsafe {
            let text = take_string(ffi::openmpt_module_format_pattern_row_channel(
                self.raw, pattern, row, channel, 0, 1,
            ));
            let highlight = take_string(ffi::openmpt_module_highlight_pattern_row_channel(
                self.raw, pattern, row, channel, 0, 1,
            ));
            (text, highlight)
        }
    }

    pub fn metadata(&self, key: &str) -> String {
        let key = cstring(key);
        unsafe { take_string(ffi::openmpt_module_get_metadata(self.raw, key.as_ptr())) }
    }
}

/// libopenmpt's library version as `major.minor.patch`.
pub fn library_version() -> String {
    let version = unsafe { ffi::openmpt_get_library_version() };
    format!("{}.{}.{}", version >> 24, (version >> 16) & 0xff, version & 0xffff)
}

/// Lower-case file extensions libopenmpt can load.
pub fn supported_extensions() -> Vec<String> {
    let raw = unsafe { take_string(ffi::openmpt_get_supported_extensions()) };
    raw.split(';').filter(|s| !s.is_empty()).map(|s| s.to_ascii_lowercase()).collect()
}

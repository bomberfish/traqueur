//! Raw bindings to the subset of the libopenmpt C API that traqueur uses.
#![allow(non_camel_case_types, dead_code)]

use std::os::raw::{c_char, c_int, c_void};

#[repr(C)]
pub struct openmpt_module {
    _private: [u8; 0],
}

#[repr(C)]
pub struct openmpt_module_ext {
    _private: [u8; 0],
}

#[repr(C)]
pub struct openmpt_module_initial_ctl {
    pub ctl: *const c_char,
    pub value: *const c_char,
}

pub type openmpt_log_func = Option<unsafe extern "C" fn(message: *const c_char, user: *mut c_void)>;
pub type openmpt_error_func = Option<unsafe extern "C" fn(error: c_int, user: *mut c_void) -> c_int>;

type Ext = *mut openmpt_module_ext;

/// `openmpt_module_ext_interface_interactive`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Interactive {
    pub set_current_speed: Option<unsafe extern "C" fn(Ext, i32) -> c_int>,
    pub set_current_tempo: Option<unsafe extern "C" fn(Ext, i32) -> c_int>,
    pub set_tempo_factor: Option<unsafe extern "C" fn(Ext, f64) -> c_int>,
    pub get_tempo_factor: Option<unsafe extern "C" fn(Ext) -> f64>,
    pub set_pitch_factor: Option<unsafe extern "C" fn(Ext, f64) -> c_int>,
    pub get_pitch_factor: Option<unsafe extern "C" fn(Ext) -> f64>,
    pub set_global_volume: Option<unsafe extern "C" fn(Ext, f64) -> c_int>,
    pub get_global_volume: Option<unsafe extern "C" fn(Ext) -> f64>,
    pub set_channel_volume: Option<unsafe extern "C" fn(Ext, i32, f64) -> c_int>,
    pub get_channel_volume: Option<unsafe extern "C" fn(Ext, i32) -> f64>,
    pub set_channel_mute_status: Option<unsafe extern "C" fn(Ext, i32, c_int) -> c_int>,
    pub get_channel_mute_status: Option<unsafe extern "C" fn(Ext, i32) -> c_int>,
    pub set_instrument_mute_status: Option<unsafe extern "C" fn(Ext, i32, c_int) -> c_int>,
    pub get_instrument_mute_status: Option<unsafe extern "C" fn(Ext, i32) -> c_int>,
    pub play_note: Option<unsafe extern "C" fn(Ext, i32, i32, f64, f64) -> i32>,
    pub stop_note: Option<unsafe extern "C" fn(Ext, i32) -> c_int>,
}

pub const RENDER_MASTERGAIN_MILLIBEL: c_int = 1;
pub const RENDER_STEREOSEPARATION_PERCENT: c_int = 2;
pub const RENDER_INTERPOLATIONFILTER_LENGTH: c_int = 3;
pub const RENDER_VOLUMERAMPING_STRENGTH: c_int = 4;

unsafe extern "C" {
    pub fn openmpt_get_library_version() -> u32;
    pub fn openmpt_free_string(s: *const c_char);
    pub fn openmpt_get_string(key: *const c_char) -> *const c_char;
    pub fn openmpt_get_supported_extensions() -> *const c_char;

    pub fn openmpt_log_func_silent(message: *const c_char, user: *mut c_void);
    pub fn openmpt_error_func_ignore(error: c_int, user: *mut c_void) -> c_int;

    pub fn openmpt_module_ext_create_from_memory(
        filedata: *const c_void,
        filesize: usize,
        logfunc: openmpt_log_func,
        loguser: *mut c_void,
        errfunc: openmpt_error_func,
        erruser: *mut c_void,
        error: *mut c_int,
        error_message: *mut *const c_char,
        ctls: *const openmpt_module_initial_ctl,
    ) -> *mut openmpt_module_ext;
    pub fn openmpt_module_ext_destroy(mod_ext: *mut openmpt_module_ext);
    pub fn openmpt_module_ext_get_module(mod_ext: *mut openmpt_module_ext) -> *mut openmpt_module;
    pub fn openmpt_module_ext_get_interface(
        mod_ext: *mut openmpt_module_ext,
        interface_id: *const c_char,
        interface: *mut c_void,
        interface_size: usize,
    ) -> c_int;

    pub fn openmpt_module_select_subsong(m: *mut openmpt_module, subsong: i32) -> c_int;
    pub fn openmpt_module_get_selected_subsong(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_set_repeat_count(m: *mut openmpt_module, repeat_count: i32) -> c_int;
    pub fn openmpt_module_get_duration_seconds(m: *mut openmpt_module) -> f64;
    pub fn openmpt_module_set_position_seconds(m: *mut openmpt_module, seconds: f64) -> f64;
    pub fn openmpt_module_get_position_seconds(m: *mut openmpt_module) -> f64;
    pub fn openmpt_module_set_position_order_row(m: *mut openmpt_module, order: i32, row: i32) -> f64;
    pub fn openmpt_module_get_time_at_position(m: *mut openmpt_module, order: i32, row: i32) -> f64;
    pub fn openmpt_module_set_render_param(m: *mut openmpt_module, param: c_int, value: i32) -> c_int;

    pub fn openmpt_module_read_float_mono(
        m: *mut openmpt_module,
        samplerate: i32,
        count: usize,
        mono: *mut f32,
    ) -> usize;
    pub fn openmpt_module_read_float_stereo(
        m: *mut openmpt_module,
        samplerate: i32,
        count: usize,
        left: *mut f32,
        right: *mut f32,
    ) -> usize;
    pub fn openmpt_module_read_interleaved_float_stereo(
        m: *mut openmpt_module,
        samplerate: i32,
        count: usize,
        interleaved_stereo: *mut f32,
    ) -> usize;

    pub fn openmpt_module_get_metadata_keys(m: *mut openmpt_module) -> *const c_char;
    pub fn openmpt_module_get_metadata(m: *mut openmpt_module, key: *const c_char) -> *const c_char;

    pub fn openmpt_module_get_current_estimated_bpm(m: *mut openmpt_module) -> f64;
    pub fn openmpt_module_get_current_speed(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_current_tempo2(m: *mut openmpt_module) -> f64;
    pub fn openmpt_module_get_current_order(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_current_pattern(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_current_row(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_current_playing_channels(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_current_channel_vu_left(m: *mut openmpt_module, channel: i32) -> f32;
    pub fn openmpt_module_get_current_channel_vu_right(m: *mut openmpt_module, channel: i32) -> f32;

    pub fn openmpt_module_get_num_subsongs(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_num_channels(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_num_orders(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_num_patterns(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_num_instruments(m: *mut openmpt_module) -> i32;
    pub fn openmpt_module_get_num_samples(m: *mut openmpt_module) -> i32;

    pub fn openmpt_module_get_subsong_name(m: *mut openmpt_module, index: i32) -> *const c_char;
    pub fn openmpt_module_get_channel_name(m: *mut openmpt_module, index: i32) -> *const c_char;
    pub fn openmpt_module_get_order_name(m: *mut openmpt_module, index: i32) -> *const c_char;
    pub fn openmpt_module_get_pattern_name(m: *mut openmpt_module, index: i32) -> *const c_char;
    pub fn openmpt_module_get_instrument_name(m: *mut openmpt_module, index: i32) -> *const c_char;
    pub fn openmpt_module_get_sample_name(m: *mut openmpt_module, index: i32) -> *const c_char;

    pub fn openmpt_module_get_order_pattern(m: *mut openmpt_module, order: i32) -> i32;
    pub fn openmpt_module_get_pattern_num_rows(m: *mut openmpt_module, pattern: i32) -> i32;
    pub fn openmpt_module_get_pattern_rows_per_beat(m: *mut openmpt_module, pattern: i32) -> i32;
    pub fn openmpt_module_get_pattern_rows_per_measure(m: *mut openmpt_module, pattern: i32) -> i32;
    pub fn openmpt_module_get_pattern_row_channel_command(
        m: *mut openmpt_module,
        pattern: i32,
        row: i32,
        channel: i32,
        command: c_int,
    ) -> u8;
    pub fn openmpt_module_format_pattern_row_channel(
        m: *mut openmpt_module,
        pattern: i32,
        row: i32,
        channel: i32,
        width: usize,
        pad: c_int,
    ) -> *const c_char;
    pub fn openmpt_module_highlight_pattern_row_channel(
        m: *mut openmpt_module,
        pattern: i32,
        row: i32,
        channel: i32,
        width: usize,
        pad: c_int,
    ) -> *const c_char;

    // Per-channel taps, added by the patch in vendor/libopenmpt.
    #[cfg(feature = "vendored-libopenmpt")]
    pub fn openmpt_module_tap_enable(m: *mut openmpt_module, capacity: usize) -> i32;
    #[cfg(feature = "vendored-libopenmpt")]
    pub fn openmpt_module_tap_clear(m: *mut openmpt_module);
    #[cfg(feature = "vendored-libopenmpt")]
    pub fn openmpt_module_tap_read(
        m: *mut openmpt_module,
        channel: i32,
        dst: *mut f32,
        count: usize,
    ) -> usize;

    pub fn openmpt_module_ctl_set_boolean(m: *mut openmpt_module, ctl: *const c_char, value: c_int) -> c_int;
    pub fn openmpt_module_ctl_set_integer(m: *mut openmpt_module, ctl: *const c_char, value: i64) -> c_int;
    pub fn openmpt_module_ctl_set_floatingpoint(m: *mut openmpt_module, ctl: *const c_char, value: f64) -> c_int;
    pub fn openmpt_module_ctl_set_text(m: *mut openmpt_module, ctl: *const c_char, value: *const c_char) -> c_int;
}

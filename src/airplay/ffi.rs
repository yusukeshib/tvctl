//! Declarations of UxPlay's receiver library (vendor/uxplay/lib, compiled by
//! build.rs). Layouts follow `raop.h`, `stream.h` and `dnssd.h` of the vendored
//! version exactly; keep them in sync when updating it.

#![allow(dead_code)]

use std::ffi::{c_char, c_int, c_uchar, c_ushort, c_void};

#[repr(C)]
pub struct Raop {
    _private: [u8; 0],
}

#[repr(C)]
pub struct Dnssd {
    _private: [u8; 0],
}

#[repr(C)]
pub struct RaopNtp {
    _private: [u8; 0],
}

/// `video_decode_struct`: one access unit, Annex-B NAL units.
#[repr(C)]
pub struct VideoDecode {
    pub is_h265: bool,
    pub nal_count: c_int,
    pub data: *mut c_uchar,
    pub data_len: c_int,
    /// Presentation time on this Mac's realtime clock, ns since 1970.
    pub ntp_time_local: u64,
    pub ntp_time_remote: u64,
}

/// `audio_decode_struct`: one compressed audio frame.
#[repr(C)]
pub struct AudioDecode {
    pub data: *mut c_uchar,
    /// Compression type: 1 PCM, 2 ALAC, 4 AAC-LC, 8 AAC-ELD.
    pub ct: c_uchar,
    pub data_len: c_int,
    pub sync_status: c_int,
    /// Presentation time on this Mac's realtime clock, ns since 1970.
    pub ntp_time_local: u64,
    pub ntp_time_remote: u64,
    pub rtp_time: u32,
    pub seqnum: c_ushort,
}

/// `playback_info_t` (HLS only; never read here).
#[repr(C)]
pub struct PlaybackInfo {
    _private: [u8; 0],
}

pub const VIDEO_CODEC_H264: c_int = 1;
pub const VIDEO_CODEC_H265: c_int = 2;

pub const LOGGER_ERR: c_int = 3;
pub const LOGGER_WARNING: c_int = 4;
pub const LOGGER_INFO: c_int = 6;
pub const LOGGER_DEBUG: c_int = 7;

type Cls = *mut c_void;

/// `struct raop_callbacks_s`, field for field.
#[repr(C)]
pub struct Callbacks {
    pub cls: Cls,
    pub audio_process: Option<unsafe extern "C" fn(Cls, *mut RaopNtp, *mut AudioDecode)>,
    pub video_process: Option<unsafe extern "C" fn(Cls, *mut RaopNtp, *mut VideoDecode)>,
    pub video_pause: Option<unsafe extern "C" fn(Cls)>,
    pub video_resume: Option<unsafe extern "C" fn(Cls)>,
    pub conn_feedback: Option<unsafe extern "C" fn(Cls)>,
    pub conn_reset: Option<unsafe extern "C" fn(Cls, c_int)>,
    pub video_reset: Option<unsafe extern "C" fn(Cls, c_int)>,
    pub conn_init: Option<unsafe extern "C" fn(Cls)>,
    pub conn_destroy: Option<unsafe extern "C" fn(Cls)>,
    pub audio_flush: Option<unsafe extern "C" fn(Cls)>,
    pub video_flush: Option<unsafe extern "C" fn(Cls)>,
    pub audio_set_client_volume: Option<unsafe extern "C" fn(Cls) -> f64>,
    pub audio_set_volume: Option<unsafe extern "C" fn(Cls, f32)>,
    pub audio_set_metadata: Option<unsafe extern "C" fn(Cls, *const c_void, c_int)>,
    pub audio_set_coverart: Option<unsafe extern "C" fn(Cls, *const c_void, c_int)>,
    pub audio_stop_coverart_rendering: Option<unsafe extern "C" fn(Cls)>,
    pub audio_remote_control_id: Option<unsafe extern "C" fn(Cls, *const c_char, *const c_char)>,
    pub audio_set_progress: Option<unsafe extern "C" fn(Cls, *mut u32, *mut u32, *mut u32)>,
    pub audio_get_format: Option<
        unsafe extern "C" fn(Cls, *mut c_uchar, *mut c_ushort, *mut bool, *mut bool, *mut u64),
    >,
    pub video_report_size:
        Option<unsafe extern "C" fn(Cls, *mut f32, *mut f32, *mut f32, *mut f32)>,
    pub mirror_video_running: Option<unsafe extern "C" fn(Cls, bool)>,
    pub report_client_request:
        Option<unsafe extern "C" fn(Cls, *mut c_char, *mut c_char, *mut c_char, *mut bool)>,
    pub display_pin: Option<unsafe extern "C" fn(Cls, *mut c_char)>,
    pub register_client:
        Option<unsafe extern "C" fn(Cls, *const c_char, *const c_char, *const c_char)>,
    pub check_register: Option<unsafe extern "C" fn(Cls, *const c_char) -> bool>,
    pub passwd: Option<unsafe extern "C" fn(Cls, *mut c_int) -> *const c_char>,
    pub export_dacp: Option<unsafe extern "C" fn(Cls, *const c_char, *const c_char)>,
    pub video_set_codec: Option<unsafe extern "C" fn(Cls, c_int) -> c_int>,
    pub on_video_play: Option<unsafe extern "C" fn(Cls, *const c_char, f32)>,
    pub on_video_scrub: Option<unsafe extern "C" fn(Cls, f32)>,
    pub on_video_rate: Option<unsafe extern "C" fn(Cls, f32)>,
    pub on_video_stop: Option<unsafe extern "C" fn(Cls)>,
    pub on_video_acquire_playback_info: Option<unsafe extern "C" fn(Cls, *mut PlaybackInfo)>,
    pub on_video_playlist_remove: Option<unsafe extern "C" fn(Cls) -> f32>,
}

pub type LogCallback = unsafe extern "C" fn(Cls, c_int, *const c_char);

unsafe extern "C" {
    pub fn raop_init(callbacks: *mut Callbacks) -> *mut Raop;
    pub fn raop_init2(
        raop: *mut Raop,
        nohold: c_int,
        device_id: *const c_char,
        keyfile: *const c_char,
    ) -> c_int;
    pub fn raop_set_log_level(raop: *mut Raop, level: c_int);
    pub fn raop_set_log_callback(raop: *mut Raop, callback: LogCallback, cls: Cls);
    pub fn raop_set_plist(raop: *mut Raop, item: *const c_char, value: c_int) -> c_int;
    pub fn raop_set_port(raop: *mut Raop, port: c_ushort);
    pub fn raop_set_udp_ports(raop: *mut Raop, ports: *mut c_ushort);
    pub fn raop_set_tcp_ports(raop: *mut Raop, ports: *mut c_ushort);
    pub fn raop_get_port(raop: *mut Raop) -> c_ushort;
    pub fn raop_start_httpd(raop: *mut Raop, port: *mut c_ushort) -> c_int;
    pub fn raop_stop_httpd(raop: *mut Raop);
    pub fn raop_set_dnssd(raop: *mut Raop, dnssd: *mut Dnssd);
    pub fn raop_destroy(raop: *mut Raop);
    pub fn raop_remove_known_connections(raop: *mut Raop);

    pub fn dnssd_init(
        name: *const c_char,
        name_len: c_int,
        hw_addr: *const c_char,
        hw_addr_len: c_int,
        error: *mut c_int,
        pin_pw: c_uchar,
    ) -> *mut Dnssd;
    pub fn dnssd_register_raop(dnssd: *mut Dnssd, port: c_ushort) -> c_int;
    pub fn dnssd_register_airplay(dnssd: *mut Dnssd, port: c_ushort) -> c_int;
    pub fn dnssd_unregister_raop(dnssd: *mut Dnssd);
    pub fn dnssd_unregister_airplay(dnssd: *mut Dnssd);
    pub fn dnssd_set_airplay_features(dnssd: *mut Dnssd, bit: c_int, val: c_int);
    pub fn dnssd_destroy(dnssd: *mut Dnssd);
}

/// AirPlay feature bits 0-31 as UxPlay 1.73.7 sets them (mirroring and
/// audio; no AirPlay video/HLS, no H.265). Bits 32-63 keep the library's
/// defaults.
pub const FEATURES: [(c_int, c_int); 32] = [
    (0, 0),
    (1, 1),
    (2, 1),
    (3, 0),
    (4, 0),
    (5, 1),
    (6, 1),
    (7, 1),
    (8, 0),
    (9, 1),
    (10, 1),
    (11, 1),
    (12, 1),
    (13, 1),
    (14, 1),
    (15, 1),
    (16, 1),
    (17, 1),
    (18, 1),
    (19, 1),
    (20, 1),
    (21, 1),
    (22, 1),
    (23, 0),
    (24, 0),
    (25, 1),
    (26, 0),
    (27, 1),
    (28, 1),
    (29, 0),
    (30, 1),
    (31, 0),
];

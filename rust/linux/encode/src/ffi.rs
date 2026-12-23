//! The C side, `csrc/encode.h`, field by field.
use std::ffi::{c_char, c_int, c_void};

/// `RL_REFUSED`
pub const REFUSED: c_int = -0x7265;

#[repr(C)]
pub struct Settings {
    pub codec: *const c_char,
    pub device: *const c_char,
    pub preset: *const c_char,
    pub options: *const c_char,
    pub width: i32,
    pub height: i32,
    pub fps_num: i32,
    pub fps_den: i32,
    pub bitrate_kbps: i32,
    pub vbv_kbits: i32,
    pub slices: i32,
    pub threads: i32,
    pub references: i32,
    pub ten_bit: i32,
    pub yuv444: i32,
    pub whole_frames: i32,
    pub multipass: i32,
    pub split: i32,
    pub primaries: i32,
    pub transfer: i32,
    pub matrix: i32,
    pub full_range: i32,
    pub hdr: i32,
    pub display_primaries: [[u16; 2]; 3],
    pub white_point: [u16; 2],
    pub max_luminance: u32,
    pub min_luminance: u32,
    pub max_cll: u16,
    pub max_fall: u16,
}
#[repr(C)]
pub struct DmaBuf {
    pub planes: i32,
    pub fds: [i32; 4],
    pub offsets: [u32; 4],
    pub strides: [u32; 4],
    pub fourcc: u32,
    pub width: u32,
    pub height: u32,
    pub modifier: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Plane {
    pub data: *mut u8,
    pub stride: i32,
}
#[repr(C)]
pub struct Piece {
    pub data: *const u8,
    pub size: usize,
    pub last: i32,
    pub keyframe: i32,
}
pub type Emit = unsafe extern "C" fn(*mut c_void, *const Piece);
#[repr(C)]
pub struct X264 {
    _private: [u8; 0],
}
#[repr(C)]
pub struct Av {
    _private: [u8; 0],
}

unsafe extern "C" {
    pub fn rl_x264_open(settings: *const Settings, error: *mut c_char, room: usize) -> *mut X264;
    pub fn rl_x264_close(e: *mut X264);
    pub fn rl_x264_planes(e: *mut X264, planes: *mut Plane) -> c_int;
    pub fn rl_x264_encode(
        e: *mut X264,
        number: i64,
        keyframe: c_int,
        emit: Emit,
        context: *mut c_void,
    ) -> c_int;
    pub fn rl_x264_bitrate(e: *mut X264, kbps: i32, vbv_kbits: i32) -> c_int;
    pub fn rl_x264_invalidate(e: *mut X264, from: i64) -> c_int;

    pub fn rl_av_prepare(device: *const c_char, error: *mut c_char, room: usize) -> c_int;
    pub fn rl_av_open(settings: *const Settings, error: *mut c_char, room: usize) -> *mut Av;
    pub fn rl_av_close(e: *mut Av);
    pub fn rl_av_planes(e: *mut Av, planes: *mut Plane, error: *mut c_char, room: usize) -> c_int;
    pub fn rl_av_encode(
        e: *mut Av,
        image: *const DmaBuf,
        number: i64,
        keyframe: c_int,
        emit: Emit,
        context: *mut c_void,
        error: *mut c_char,
        room: usize,
    ) -> c_int;
    pub fn rl_av_follows(e: *const Av) -> c_int;
    pub fn rl_av_bitrate(
        e: *mut Av,
        kbps: i32,
        vbv_kbits: i32,
        follow: c_int,
        error: *mut c_char,
        room: usize,
    ) -> c_int;
    #[cfg(test)]
    pub fn rl_convert_once(
        s: *const Settings,
        bgr0: *const u8,
        width: c_int,
        height: c_int,
        out: *mut u8,
        length: usize,
        times: c_int,
        error: *mut c_char,
        room: usize,
    ) -> c_int;
}

//! `kernel/rubylight-vdisplay/include/uapi/rubylight_vdisplay.h`, whose comments say what the
//! fields mean. A test compiles that header and compares every size, offset and number.

pub const ABI_MAJOR: u32 = 1;
pub const ABI_MINOR: u32 = 0;
pub const IDENTITY_LEN: usize = 16;
pub const NAME_LEN: usize = 32;
pub const MAX_PLANES: usize = 4;
pub const MAX_DAMAGE: usize = 16;
pub const FEATURE_FRAMES: u64 = 1 << 0;
pub const FEATURE_CURSOR: u64 = 1 << 1;
pub const FEATURE_HDR: u64 = 1 << 2;
pub const FEATURE_VRR: u64 = 1 << 3;
pub const FEATURE_PLANE_TRANSFORM: u64 = 1 << 4;
pub const FEATURE_COLOR: u64 = 1 << 5;
pub const FEATURE_EXPLICIT_SYNC: u64 = 1 << 6;
pub const FEATURE_IMPORT_PASSTHROUGH: u64 = 1 << 7;
pub const FEATURE_REATTACH: u64 = 1 << 8;
pub const FEATURE_CURSOR_HOTSPOT: u64 = 1 << 9;
pub const FEATURE_PHASE: u64 = 1 << 10;
pub const MODE_PREFERRED: u32 = 1 << 0;
pub const DISPLAY_HDR: u32 = 1 << 0;
pub const DISPLAY_VRR: u32 = 1 << 1;
pub const DISPLAY_CURSOR: u32 = 1 << 2;
pub const DISPLAY_TRANSFORM: u32 = 1 << 3;
pub const DISPLAY_COLOR: u32 = 1 << 4;
pub const DISPLAY_AT_VBLANK: u32 = 1 << 5;
pub const DISPLAY_STANDBY: u32 = 1 << 6;
pub const CREATE_EXACT_SLOT: u32 = 1 << 0;
pub const CREATE_NO_REATTACH: u32 = 1 << 1;
pub const LIST_OWNED: u32 = 1 << 0;
pub const LIST_IN_GRACE: u32 = 1 << 1;
pub const LIST_ACTIVE: u32 = 1 << 2;
pub const CONFIGURE_MODES: u32 = 1 << 0;
pub const CONFIGURE_EDID: u32 = 1 << 1;
pub const CONFIGURE_FLAGS: u32 = 1 << 2;
pub const CONFIGURE_GRACE: u32 = 1 << 3;
pub const CONFIGURE_HOLD: u32 = 1 << 4;
pub const CONFIGURE_VRR_MIN: u32 = 1 << 5;
pub const CONFIGURE_SIZE: u32 = 1 << 6;
pub const CONFIGURE_MAX_BPC: u32 = 1 << 7;
pub const CONFIGURE_REPLUG: u32 = 1 << 0;
pub const ACQUIRE_EXPORT: u32 = 1 << 0;
pub const ACQUIRE_REPEAT: u32 = 1 << 1;
pub const FRAME_FENCED: u32 = 1 << 0;
pub const FRAME_FULL_DAMAGE: u32 = 1 << 1;
pub const FRAME_MODESET: u32 = 1 << 2;
pub const FRAME_NO_MODIFIER: u32 = 1 << 3;
pub const FRAME_IMPORTED: u32 = 1 << 4;
pub const FRAME_REPEATED: u32 = 1 << 5;
pub const RELEASE_OVERRUN: u32 = 1 << 0;
pub const STATE_ACTIVE: u32 = 1 << 0;
pub const STATE_VRR: u32 = 1 << 1;
pub const PHASE_SET: u32 = 1 << 0;
pub const PHASE_ANCHOR: u32 = 1 << 1;
pub const PHASE_SHIFT: u32 = 1 << 2;
pub const PHASE_RATE: u32 = 1 << 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Info {
    pub abi_major: u32,
    pub abi_minor: u32,
    pub features: u64,
    pub max_displays: u32,
    pub max_modes: u32,
    pub max_edid_bytes: u32,
    pub max_held_frames: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub min_refresh_mhz: u32,
    pub max_refresh_mhz: u32,
    pub max_cursor_size: u32,
    pub max_damage_rects: u32,
    pub max_grace_ms: u32,
    pub max_hold_vblanks: u32,
    pub drm_major: u32,
    pub drm_minor: u32,
    pub driver_version: [u8; NAME_LEN],
    pub reserved: [u64; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub flags: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Create {
    pub flags: u32,
    pub mode_count: u32,
    pub modes_ptr: u64,
    pub edid_ptr: u64,
    pub edid_len: u32,
    pub grace_ms: u32,
    pub identity: [u8; IDENTITY_LEN],
    pub name: [u8; NAME_LEN],
    pub slot: u32,
    pub create_flags: u32,
    pub hold_vblanks: u32,
    pub vrr_min_mhz: u32,
    pub width_mm: u32,
    pub height_mm: u32,
    pub max_bpc: u32,
    pub fd: i32,
    pub display_id: u32,
    pub connector_id: u32,
    pub crtc_id: u32,
    pub assigned_slot: u32,
    pub reattached: u32,
    pub pad: u32,
    pub connector: [u8; NAME_LEN],
    pub generation: u64,
    pub reserved: [u64; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ListEntry {
    pub display_id: u32,
    pub slot: u32,
    pub connector_id: u32,
    pub state: u32,
    pub uid: u32,
    pub grace_left_ms: u32,
    pub name: [u8; NAME_LEN],
    pub connector: [u8; NAME_LEN],
    pub identity: [u8; IDENTITY_LEN],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct List {
    pub entries_ptr: u64,
    pub count: u32,
    pub entry_size: u32,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Configure {
    pub mask: u32,
    pub options: u32,
    pub modes_ptr: u64,
    pub edid_ptr: u64,
    pub mode_count: u32,
    pub edid_len: u32,
    pub flags: u32,
    pub grace_ms: u32,
    pub hold_vblanks: u32,
    pub vrr_min_mhz: u32,
    pub width_mm: u32,
    pub height_mm: u32,
    pub max_bpc: u32,
    pub pad: u32,
    pub reserved: [u64; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct HdrMetadata {
    pub valid: u32,
    pub eotf: u8,
    pub metadata_type: u8,
    pub primaries: [[u16; 2]; 3],
    pub white_point: [u16; 2],
    pub max_mastering_luminance: u16,
    pub min_mastering_luminance: u16,
    pub max_cll: u16,
    pub max_fall: u16,
    pub pad: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Rect {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Acquire {
    pub flags: u32,
    pub frame_flags: u32,
    pub frame_id: u64,
    pub buffer_id: u64,
    pub dropped: u64,
    pub commit_ns: u64,
    pub publish_ns: u64,
    pub vblank_ns: u64,
    pub modifier: u64,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub num_planes: u32,
    pub pitches: [u32; MAX_PLANES],
    pub offsets: [u32; MAX_PLANES],
    pub fds: [i32; MAX_PLANES],
    pub fence_fd: i32,
    pub mode_width: u32,
    pub mode_height: u32,
    pub refresh_mhz: u32,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub dst_x: i32,
    pub dst_y: i32,
    pub dst_w: u32,
    pub dst_h: u32,
    pub rotation: u32,
    pub colorspace: u32,
    pub max_bpc: u32,
    pub damage_count: u32,
    pub damage: [Rect; MAX_DAMAGE],
    pub hdr: HdrMetadata,
    pub color_serial: u64,
    pub generation: u64,
    pub reserved: [u64; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Export {
    pub frame_id: u64,
    pub fds: [i32; MAX_PLANES],
    pub flags: u32,
    pub num_planes: u32,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Release {
    pub frame_id: u64,
    pub fence_fd: i32,
    pub flags: u32,
    pub status: u32,
    pub pad: u32,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    pub known_image: u64,
    pub image_ptr: u64,
    pub image_len: u32,
    pub flags: u32,
    pub serial: u64,
    pub image_serial: u64,
    pub update_ns: u64,
    pub x: i32,
    pub y: i32,
    pub hot_x: i32,
    pub hot_y: i32,
    pub visible: u32,
    pub hotspot_valid: u32,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub fourcc: u32,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    pub serial: u64,
    pub flags: u32,
    pub display_flags: u32,
    pub mode_width: u32,
    pub mode_height: u32,
    pub refresh_num: u32,
    pub refresh_den: u32,
    pub colorspace: u32,
    pub max_bpc: u32,
    pub hdr: HdrMetadata,
    pub color_serial: u64,
    pub cursor_serial: u64,
    pub generation: u64,
    pub on_ns: u64,
    pub hotplug_ns: u64,
    pub probe_ns: u64,
    pub modeset_ns: u64,
    pub first_frame_ns: u64,
    pub first_acquire_ns: u64,
    pub reserved: [u64; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ColorLut {
    pub red: u16,
    pub green: u16,
    pub blue: u16,
    pub reserved: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Color {
    pub serial: u64,
    pub degamma_ptr: u64,
    pub gamma_ptr: u64,
    pub degamma_len: u32,
    pub gamma_len: u32,
    pub ctm_valid: u32,
    pub flags: u32,
    pub ctm: [u64; 9],
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Phase {
    pub flags: u32,
    pub rate_ppb: i32,
    pub anchor_ns: u64,
    pub shift_ns: i64,
    pub max_slew_ns: u32,
    pub pad: u32,
    pub last_vblank_ns: u64,
    pub next_vblank_ns: u64,
    pub vblank_count: u64,
    pub period_ps: u64,
    pub pending_ns: i64,
    pub reserved: [u64; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    pub commits: u64,
    pub frames: u64,
    pub acquired: u64,
    pub dropped: u64,
    pub overruns: u64,
    pub held_vblanks: u64,
    pub unchanged: u64,
    pub cursor_updates: u64,
    pub cursor_images: u64,
    pub modesets: u64,
    pub vblanks: u64,
    pub vblanks_missed: u64,
    pub vblank_late_sum_ns: u64,
    pub vblank_late_max_ns: u64,
    pub acquire_delay_sum_ns: u64,
    pub acquire_delay_max_ns: u64,
    pub held_now: u64,
    pub reserved: [u64; 7],
}

const fn ioc(direction: u32, number: u32, size: usize) -> u32 {
    (direction << 30) | ((size as u32) << 16) | (IOC_MAGIC << 8) | number
}

pub const IOC_MAGIC: u32 = 0xD8;
pub const IOC_INFO: u32 = ioc(2, 0x00, size_of::<Info>());
pub const IOC_CREATE: u32 = ioc(3, 0x01, size_of::<Create>());
pub const IOC_LIST: u32 = ioc(3, 0x02, size_of::<List>());
pub const IOC_DESTROY: u32 = ioc(0, 0x10, 0);
pub const IOC_CONFIGURE: u32 = ioc(1, 0x11, size_of::<Configure>());
pub const IOC_STATE: u32 = ioc(2, 0x12, size_of::<State>());
pub const IOC_ACQUIRE: u32 = ioc(3, 0x13, size_of::<Acquire>());
pub const IOC_EXPORT: u32 = ioc(3, 0x14, size_of::<Export>());
pub const IOC_RELEASE: u32 = ioc(3, 0x15, size_of::<Release>());
pub const IOC_CURSOR: u32 = ioc(3, 0x16, size_of::<Cursor>());
pub const IOC_COLOR: u32 = ioc(3, 0x17, size_of::<Color>());
pub const IOC_STATS: u32 = ioc(2, 0x18, size_of::<Stats>());
pub const IOC_PHASE: u32 = ioc(3, 0x19, size_of::<Phase>());

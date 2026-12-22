/* SPDX-License-Identifier: GPL-2.0 WITH Linux-syscall-note */
/*
 * Rubylight virtual display: control and frame handover interface.
 *
 * /dev/rubylight-vdisplay is the control node. RVD_IOC_CREATE on it plugs a
 * monitor into a free connector of the driver's DRM device, which exists as long
 * as the module is loaded, and returns a display file descriptor. Everything
 * about that monitor happens on the display fd, and the monitor goes away when
 * its last reference is closed. Neither waits for the compositor.
 *
 * poll() on a display fd:
 *   POLLIN   a frame newer than the last one acquired is ready
 *   POLLPRI  rvd_state::serial or rvd_cursor::serial changed since last read
 *   POLLHUP  the display is gone (removed, or the driver is unloading)
 *
 * Extending the interface: every structure may grow at its end. The kernel
 * takes the size from the ioctl number, treats missing trailing fields as
 * zero, and refuses (E2BIG) non-zero trailing bytes it does not know. Unknown
 * flags and non-zero reserved fields are refused with EINVAL. All structures
 * have the same layout for 32-bit and 64-bit callers.
 *
 * All times are CLOCK_MONOTONIC in nanoseconds.
 */
#ifndef _UAPI_RUBYLIGHT_VDISPLAY_H
#define _UAPI_RUBYLIGHT_VDISPLAY_H

#include <linux/ioctl.h>
#include <linux/types.h>

#define RVD_ABI_MAJOR		1	/* incompatible changes */
#define RVD_ABI_MINOR		0	/* additions */

#define RVD_CONTROL_NODE	"/dev/rubylight-vdisplay"
#define RVD_DRM_DRIVER_NAME	"rubylight"

#define RVD_IDENTITY_LEN	16
#define RVD_NAME_LEN		32
#define RVD_MAX_PLANES		4
#define RVD_MAX_DAMAGE		16

/* struct rvd_info::features */
#define RVD_FEATURE_FRAMES		(1ULL << 0)	/* frame handover */
#define RVD_FEATURE_CURSOR		(1ULL << 1)	/* separate cursor plane */
#define RVD_FEATURE_HDR			(1ULL << 2)	/* HDR metadata, 10 bit and FP16 */
#define RVD_FEATURE_VRR			(1ULL << 3)	/* variable refresh rate */
#define RVD_FEATURE_PLANE_TRANSFORM	(1ULL << 4)	/* scaling, rotation left to the consumer */
#define RVD_FEATURE_COLOR		(1ULL << 5)	/* gamma, CTM left to the consumer */
#define RVD_FEATURE_EXPLICIT_SYNC	(1ULL << 6)	/* fences in and out as sync_file */
#define RVD_FEATURE_IMPORT_PASSTHROUGH	(1ULL << 7)	/* foreign DMA-BUFs come back unmapped */
#define RVD_FEATURE_REATTACH		(1ULL << 8)	/* grace period and identity */
#define RVD_FEATURE_CURSOR_HOTSPOT	(1ULL << 9)	/* cursor plane has hotspot properties */
#define RVD_FEATURE_PHASE		(1ULL << 10)	/* RVD_IOC_PHASE */

struct rvd_info {
	__u32 abi_major;
	__u32 abi_minor;
	__aligned_u64 features;
	__u32 max_displays;
	__u32 max_modes;
	__u32 max_edid_bytes;
	__u32 max_held_frames;
	__u32 max_width;
	__u32 max_height;
	__u32 min_refresh_mhz;
	__u32 max_refresh_mhz;
	__u32 max_cursor_size;
	__u32 max_damage_rects;
	__u32 max_grace_ms;
	__u32 max_hold_vblanks;
	__u32 drm_major;	/* the DRM primary node of the driver */
	__u32 drm_minor;
	char driver_version[RVD_NAME_LEN];
	__aligned_u64 reserved[4];
};

/* Refresh is refresh_num / refresh_den Hz, so 60000/1001 is exact. */
struct rvd_mode {
	__u32 width;
	__u32 height;
	__u32 refresh_num;
	__u32 refresh_den;
	__u32 flags;
#define RVD_MODE_PREFERRED	(1U << 0)
	__u32 reserved;
};

/* Display properties: rvd_create::flags, rvd_configure::flags */
#define RVD_DISPLAY_HDR		(1U << 0)  /* accept HDR metadata and wide colorspaces */
#define RVD_DISPLAY_VRR		(1U << 1)  /* vrr_capable */
#define RVD_DISPLAY_CURSOR	(1U << 2)  /* consumer draws the cursor plane */
#define RVD_DISPLAY_TRANSFORM	(1U << 3)  /* consumer applies crop, scale, rotation */
#define RVD_DISPLAY_COLOR	(1U << 4)  /* consumer applies degamma, CTM, gamma */
/*
 * Hand frames over at the vblank that shows them. Without it a frame is ready
 * the moment the compositor commits it, up to a refresh period earlier.
 */
#define RVD_DISPLAY_AT_VBLANK	(1U << 5)
/*
 * Warm standby: the monitor stays plugged in and lit, but the vblank timer drops
 * to 4 Hz and frames wake nobody. Clearing it resumes at once, without a mode set.
 */
#define RVD_DISPLAY_STANDBY	(1U << 6)
#define RVD_DISPLAY_FLAGS	0x7fU

struct rvd_create {
	__u32 flags;			/* RVD_DISPLAY_* */
	__u32 mode_count;		/* at least 1 */
	__aligned_u64 modes_ptr;		/* struct rvd_mode[] */
	__aligned_u64 edid_ptr;			/* EDID, or 0 for a monitor without one */
	__u32 edid_len;			/* bytes, a multiple of 128 */
	__u32 grace_ms;			/* stay plugged in this long after the owner closes */
	__u8 identity[RVD_IDENTITY_LEN]; /* stable client id; all zero: anonymous */
	char name[RVD_NAME_LEN];	/* for logs and RVD_IOC_LIST */
	/* EAGAIN: this user creates displays too fast. ENOSPC: no slot, or over the user's share. */
	__u32 slot;			/* 1-based preferred connector, 0: chosen by identity */
	__u32 create_flags;
#define RVD_CREATE_EXACT_SLOT	(1U << 0)  /* EBUSY rather than another slot */
#define RVD_CREATE_NO_REATTACH	(1U << 1)  /* replug instead of taking over in grace */
	__u32 hold_vblanks;		/* see RVD_IOC_ACQUIRE */
	__u32 vrr_min_mhz;		/* lowest VRR refresh, 0: a third of the mode's */
	__u32 width_mm;
	__u32 height_mm;
	__u32 max_bpc;			/* 8 to 16; 0: 8, or 10 with HDR */
	/* out */
	__s32 fd;
	__u32 display_id;
	__u32 connector_id;		/* DRM object ids */
	__u32 crtc_id;
	__u32 assigned_slot;
	__u32 reattached;		/* 1: took over a display in its grace period */
	__u32 pad;
	char connector[RVD_NAME_LEN];	/* "Virtual-3" */
	__aligned_u64 generation;		/* new for every plug-in, never reused */
	__aligned_u64 reserved[4];
};

struct rvd_list_entry {
	__u32 display_id;
	__u32 slot;
	__u32 connector_id;
	__u32 state;
#define RVD_LIST_OWNED		(1U << 0)
#define RVD_LIST_IN_GRACE	(1U << 1)
#define RVD_LIST_ACTIVE		(1U << 2)	/* the compositor lit it */
	__u32 uid;
	__u32 grace_left_ms;
	char name[RVD_NAME_LEN];
	char connector[RVD_NAME_LEN];
	__u8 identity[RVD_IDENTITY_LEN];	/* zero unless the caller's uid owns it */
};

struct rvd_list {
	__aligned_u64 entries_ptr;		/* struct rvd_list_entry[] */
	__u32 count;			/* in: room; out: displays that exist */
	__u32 entry_size;		/* sizeof(struct rvd_list_entry) */
	__aligned_u64 reserved[2];
};

/* Change a live display. One hotplug event follows, however many fields. */
struct rvd_configure {
	__u32 mask;
#define RVD_CONFIGURE_MODES	(1U << 0)
#define RVD_CONFIGURE_EDID	(1U << 1)
#define RVD_CONFIGURE_FLAGS	(1U << 2)
#define RVD_CONFIGURE_GRACE	(1U << 3)
#define RVD_CONFIGURE_HOLD	(1U << 4)
#define RVD_CONFIGURE_VRR_MIN	(1U << 5)
#define RVD_CONFIGURE_SIZE	(1U << 6)
#define RVD_CONFIGURE_MAX_BPC	(1U << 7)
	__u32 options;
/*
 * Report a disconnect and a connect around the change, for compositors that
 * read a connector's modes only when it is plugged in. The connector stays.
 */
#define RVD_CONFIGURE_REPLUG	(1U << 0)
	__aligned_u64 modes_ptr;
	__aligned_u64 edid_ptr;
	__u32 mode_count;
	__u32 edid_len;
	__u32 flags;			/* RVD_DISPLAY_* */
	__u32 grace_ms;
	__u32 hold_vblanks;
	__u32 vrr_min_mhz;
	__u32 width_mm;
	__u32 height_mm;
	__u32 max_bpc;
	__u32 pad;
	__aligned_u64 reserved[4];
};

/* CTA-861 static HDR metadata as the compositor set it, in its units. */
struct rvd_hdr_metadata {
	__u32 valid;
	__u8 eotf;			/* 0 SDR, 1 HDR gamma, 2 PQ, 3 HLG */
	__u8 metadata_type;
	__u16 primaries[3][2];		/* x, y in 0.00002, in infoframe order */
	__u16 white_point[2];
	__u16 max_mastering_luminance;	/* cd/m2 */
	__u16 min_mastering_luminance;	/* 0.0001 cd/m2 */
	__u16 max_cll;
	__u16 max_fall;
	__u16 pad;
};

struct rvd_rect {
	__s32 x1;
	__s32 y1;
	__s32 x2;
	__s32 y2;
};

/*
 * Newest frame, or EAGAIN when there is none newer than the last acquired one.
 * The frame stays held until RVD_IOC_RELEASE; EBUSY past max_held_frames.
 *
 * The image is the compositor's own buffer, not a copy. The compositor gets it
 * back when a newer frame reaches vblank, whether or not it is still held:
 * RVD_IOC_RELEASE then reports RVD_RELEASE_OVERRUN and what was read may be torn.
 * With hold_vblanks a held buffer delays that flip by up to so many vblanks; the
 * compositor waits only when the consumer is slower than the refresh. Use at
 * least 1, or copy and check for the overrun. A GPU consumer can release as soon
 * as its work is submitted, with that work's fence.
 */
struct rvd_acquire {
	__u32 flags;			/* in */
#define RVD_ACQUIRE_EXPORT	(1U << 0)	/* also return DMA-BUF fds */
/*
 * Return the newest frame again even if it was acquired before, for a consumer
 * that starts late or needs a picture of a static desktop.
 */
#define RVD_ACQUIRE_REPEAT	(1U << 1)
	__u32 frame_flags;		/* out */
#define RVD_FRAME_FENCED	(1U << 0)	/* fence_fd is still to signal */
#define RVD_FRAME_FULL_DAMAGE	(1U << 1)
#define RVD_FRAME_MODESET	(1U << 2)	/* first frame after a mode set */
#define RVD_FRAME_NO_MODIFIER	(1U << 3)	/* modifier unknown, implied by the buffer */
#define RVD_FRAME_IMPORTED	(1U << 4)	/* memory of another device */
#define RVD_FRAME_REPEATED	(1U << 5)	/* acquired before */
	__aligned_u64 frame_id;			/* also the sequence number, from 1 */
	/* Equal for every frame shown from one framebuffer: cache imports by it. */
	__aligned_u64 buffer_id;
	__aligned_u64 dropped;			/* frames replaced unseen since the last acquire */
	__aligned_u64 commit_ns;		/* the driver got the commit */
	__aligned_u64 publish_ns;		/* the frame became ready */
	__aligned_u64 vblank_ns;		/* the vblank it is due to be shown at */
	__aligned_u64 modifier;
	__u32 width;			/* of the buffer */
	__u32 height;
	__u32 fourcc;
	__u32 num_planes;
	__u32 pitches[RVD_MAX_PLANES];
	__u32 offsets[RVD_MAX_PLANES];
	__s32 fds[RVD_MAX_PLANES];	/* -1 without RVD_ACQUIRE_EXPORT */
	__s32 fence_fd;			/* sync_file, or -1 when rendering is done */
	__u32 mode_width;
	__u32 mode_height;
	__u32 refresh_mhz;
	/* Crop in the buffer, 16.16. The whole buffer without RVD_DISPLAY_TRANSFORM. */
	__u32 src_x;
	__u32 src_y;
	__u32 src_w;
	__u32 src_h;
	/* Where it goes on the display */
	__s32 dst_x;
	__s32 dst_y;
	__u32 dst_w;
	__u32 dst_h;
	__u32 rotation;			/* DRM_MODE_ROTATE_* | DRM_MODE_REFLECT_* */
	__u32 colorspace;		/* DRM_MODE_COLORIMETRY_* */
	__u32 max_bpc;
	/* Changed since the last frame acquired, in buffer coordinates. */
	__u32 damage_count;
	struct rvd_rect damage[RVD_MAX_DAMAGE];
	struct rvd_hdr_metadata hdr;
	__aligned_u64 color_serial;		/* see rvd_color */
	__aligned_u64 generation;		/* rvd_create::generation */
	__aligned_u64 reserved[4];
};

/* DMA-BUF fds of a held frame, one per plane. */
struct rvd_export {
	__aligned_u64 frame_id;
	__s32 fds[RVD_MAX_PLANES];
	__u32 flags;			/* must be 0 */
	__u32 num_planes;
	__aligned_u64 reserved[2];
};

struct rvd_release {
	__aligned_u64 frame_id;
	/*
	 * sync_file of the consumer's GPU work that reads the frame, or -1. It is
	 * added to the buffers as a read fence, which drivers with implicit sync
	 * wait for before they render into the buffer again.
	 */
	__s32 fence_fd;
	__u32 flags;			/* must be 0 */
	__u32 status;			/* out */
/* The compositor may have drawn into the buffer while the frame was held. */
#define RVD_RELEASE_OVERRUN	(1U << 0)
	__u32 pad;
	__aligned_u64 reserved[2];
};

struct rvd_cursor {
	__aligned_u64 known_image;		/* in: image_serial the caller has, 0 for none */
	__aligned_u64 image_ptr;		/* in: room for the image, may be 0 */
	__u32 image_len;		/* in: bytes there; out: bytes written */
	__u32 flags;			/* must be 0 */
	/* out */
	__aligned_u64 serial;			/* changes with every cursor update */
	__aligned_u64 image_serial;
	__aligned_u64 update_ns;
	__s32 x;			/* top left of the image on the display */
	__s32 y;
	__s32 hot_x;
	__s32 hot_y;
	__u32 visible;
	__u32 hotspot_valid;
	__u32 width;
	__u32 height;
	__u32 pitch;
	__u32 fourcc;			/* DRM_FORMAT_ARGB8888, premultiplied */
	__aligned_u64 reserved[2];
};

struct rvd_state {
	__aligned_u64 serial;			/* changes with every field but cursor_serial */
	__u32 flags;
#define RVD_STATE_ACTIVE	(1U << 0)	/* the compositor lit the display */
#define RVD_STATE_VRR		(1U << 1)	/* the compositor turned VRR on */
	__u32 display_flags;		/* RVD_DISPLAY_* */
	__u32 mode_width;		/* 0 while no mode is set */
	__u32 mode_height;
	__u32 refresh_num;		/* what the vblank timer runs at */
	__u32 refresh_den;
	__u32 colorspace;
	__u32 max_bpc;
	struct rvd_hdr_metadata hdr;
	__aligned_u64 color_serial;
	__aligned_u64 cursor_serial;
	__aligned_u64 generation;
	/*
	 * Turn-on steps, 0 until they happened: the ioctl that plugged the monitor
	 * in (or resumed it), the hotplug event, the compositor probing the
	 * connector, its first mode set, its first frame and that frame's acquire.
	 */
	__aligned_u64 on_ns;
	__aligned_u64 hotplug_ns;
	__aligned_u64 probe_ns;
	__aligned_u64 modeset_ns;
	__aligned_u64 first_frame_ns;
	__aligned_u64 first_acquire_ns;
	__aligned_u64 reserved[4];
};

/* Colour pipeline the consumer applies with RVD_DISPLAY_COLOR. */
struct rvd_color_lut {
	__u16 red;
	__u16 green;
	__u16 blue;
	__u16 reserved;
};

struct rvd_color {
	__aligned_u64 serial;			/* out */
	__aligned_u64 degamma_ptr;		/* struct rvd_color_lut[] */
	__aligned_u64 gamma_ptr;
	__u32 degamma_len;		/* in: entries of room; out: entries set, 0 linear */
	__u32 gamma_len;
	__u32 ctm_valid;
	__u32 flags;			/* must be 0 */
	__aligned_u64 ctm[9];			/* S31.32 sign-magnitude, row major */
	__aligned_u64 reserved[2];
};

/*
 * Vblank phase: lets the consumer line the compositor's frame clock up with
 * the moment its client needs a frame. The timer slews towards the wanted grid
 * by at most max_slew_ns per vblank, so the compositor never sees a jump.
 */
struct rvd_phase {
	__u32 flags;			/* in */
#define RVD_PHASE_SET		(1U << 0)	/* apply; without it only report */
#define RVD_PHASE_ANCHOR	(1U << 1)	/* vblanks at anchor_ns + n periods */
#define RVD_PHASE_SHIFT		(1U << 2)	/* move the grid by shift_ns once */
#define RVD_PHASE_RATE		(1U << 3)	/* trim the refresh by rate_ppb */
	__s32 rate_ppb;			/* positive is faster; within +-5000000 (0.5 %) */
	__aligned_u64 anchor_ns;
	__aligned_s64 shift_ns;			/* positive is later */
	__u32 max_slew_ns;		/* per vblank; 0: 1/64 of a period */
	__u32 pad;
	/* out */
	__aligned_u64 last_vblank_ns;
	__aligned_u64 next_vblank_ns;
	__aligned_u64 vblank_count;
	__aligned_u64 period_ps;		/* picoseconds, with the trim */
	__aligned_s64 pending_ns;		/* slew still to do */
	__aligned_u64 reserved[2];
};

struct rvd_stats {
	__aligned_u64 commits;			/* atomic commits that touched the display */
	__aligned_u64 frames;			/* published */
	__aligned_u64 acquired;
	__aligned_u64 dropped;			/* replaced by a newer one before acquire */
	__aligned_u64 overruns;
	__aligned_u64 held_vblanks;		/* vblanks a flip waited for the consumer */
	__aligned_u64 unchanged;		/* commits with nothing new in the picture */
	__aligned_u64 cursor_updates;
	__aligned_u64 cursor_images;
	__aligned_u64 modesets;
	__aligned_u64 vblanks;
	__aligned_u64 vblanks_missed;		/* the timer was late by whole periods */
	__aligned_u64 vblank_late_sum_ns;	/* timer lateness over all vblanks */
	__aligned_u64 vblank_late_max_ns;
	__aligned_u64 acquire_delay_sum_ns;	/* publish to first acquire */
	__aligned_u64 acquire_delay_max_ns;
	__aligned_u64 held_now;
	__aligned_u64 reserved[7];
};

#define RVD_IOC_MAGIC	0xD8

/* On the control node */
#define RVD_IOC_INFO		_IOR(RVD_IOC_MAGIC, 0x00, struct rvd_info)
#define RVD_IOC_CREATE		_IOWR(RVD_IOC_MAGIC, 0x01, struct rvd_create)
#define RVD_IOC_LIST		_IOWR(RVD_IOC_MAGIC, 0x02, struct rvd_list)

/* On a display fd */
#define RVD_IOC_DESTROY		_IO(RVD_IOC_MAGIC, 0x10)	/* now, without grace */
#define RVD_IOC_CONFIGURE	_IOW(RVD_IOC_MAGIC, 0x11, struct rvd_configure)
#define RVD_IOC_STATE		_IOR(RVD_IOC_MAGIC, 0x12, struct rvd_state)
#define RVD_IOC_ACQUIRE		_IOWR(RVD_IOC_MAGIC, 0x13, struct rvd_acquire)
#define RVD_IOC_EXPORT		_IOWR(RVD_IOC_MAGIC, 0x14, struct rvd_export)
#define RVD_IOC_RELEASE		_IOWR(RVD_IOC_MAGIC, 0x15, struct rvd_release)
#define RVD_IOC_CURSOR		_IOWR(RVD_IOC_MAGIC, 0x16, struct rvd_cursor)
#define RVD_IOC_COLOR		_IOWR(RVD_IOC_MAGIC, 0x17, struct rvd_color)
#define RVD_IOC_STATS		_IOR(RVD_IOC_MAGIC, 0x18, struct rvd_stats)
#define RVD_IOC_PHASE		_IOWR(RVD_IOC_MAGIC, 0x19, struct rvd_phase)

#endif

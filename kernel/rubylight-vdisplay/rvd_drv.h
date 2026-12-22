/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * Rubylight virtual display: internal declarations.
 *
 * One DRM device exists while the module is bound. It has RVD_SLOTS fixed
 * pipelines (rvd_slot: primary and cursor plane, CRTC, encoder, connector). A
 * display (rvd_display) is the monitor userspace plugged into a slot, and lives
 * as long as its file, its grace period or an ioctl needs it.
 *
 * Locks, outermost first:
 *   rvd->lock          mutex; which displays exist, per-user shares
 *   display->config    mutex; a display's modes and EDID
 *   dev->event_lock    DRM's; slot->flip
 *   DRM's vblank locks
 *   slot->lock         slot->display and everything a commit hands over
 *   slot->vblank.lock  the vblank timer
 * The last three are taken with interrupts off.
 */
#ifndef RVD_DRV_H
#define RVD_DRV_H

#include <linux/atomic.h>
#include <linux/dma-fence.h>
#include <linux/hrtimer.h>
#include <linux/iosys-map.h>
#include <linux/kref.h>
#include <linux/miscdevice.h>
#include <linux/mutex.h>
#include <linux/spinlock.h>
#include <linux/wait.h>
#include <linux/workqueue.h>

#include <drm/drm_atomic.h>
#include <drm/drm_connector.h>
#include <drm/drm_crtc.h>
#include <drm/drm_device.h>
#include <drm/drm_encoder.h>
#include <drm/drm_framebuffer.h>
#include <drm/drm_gem.h>
#include <drm/drm_plane.h>

#include "rubylight_vdisplay.h"

/* Renamed in 7.x; drm_atomic_commit() was a function before, which we never call. */
#ifndef RVD_HAVE_ATOMIC_COMMIT
#define drm_atomic_commit	drm_atomic_state
#define drm_atomic_commit_get	drm_atomic_state_get
#define drm_atomic_commit_put	drm_atomic_state_put
#endif

#define RVD_VERSION		"1.0.0"

#define RVD_SLOTS		16	/* DRM allows 32 planes: two per slot */
#define RVD_MAX_MODES		64
#define RVD_MAX_EDID		(8 * 128)
#define RVD_MAX_HELD		8
#define RVD_MAX_SIZE		16384
#define RVD_MIN_SIZE		16
#define RVD_MIN_REFRESH_MHZ	1000
#define RVD_MAX_REFRESH_MHZ	1000000
#define RVD_MAX_CURSOR		256
#define RVD_MAX_GRACE_MS	(10 * 60 * 1000)
#define RVD_MAX_HOLD		4
#define RVD_MAX_BPC		16
#define RVD_LUT_SIZE		1024
#define RVD_STANDBY_NS		(NSEC_PER_SEC / 4)
#define RVD_MAX_RATE_PPB	5000000

struct rvd_device;

/* A framebuffer with what the consumer needs to know about its memory. */
struct rvd_fb {
	struct drm_framebuffer base;
	u64 id;
	atomic_t holders;	/* frames of it the consumer holds */
	atomic64_t returned;	/* times the compositor got it back */
	struct mutex export_lock;
	struct dma_buf *dmabuf[DRM_FORMAT_MAX_PLANES];
};

#define to_rvd_fb(fb) container_of(fb, struct rvd_fb, base)

/* A picture the compositor committed. Immutable once published. */
struct rvd_frame {
	struct kref ref;
	struct drm_framebuffer *fb;
	struct dma_fence *fence;
	u64 returned;		/* rvd_fb::returned when published */
	u64 id;
	u64 commit_ns;
	u64 publish_ns;
	u64 vblank_ns;
	struct drm_rect src;		/* 16.16 */
	struct drm_rect dst;
	u32 rotation;
	u32 mode_width;
	u32 mode_height;
	u32 refresh_mhz;
	u32 colorspace;
	u32 max_bpc;
	u64 color_serial;
	struct rvd_hdr_metadata hdr;
};

/* A cursor picture: ARGB8888, premultiplied, tightly packed. */
struct rvd_image {
	struct kref ref;
	u64 serial;
	u32 width;
	u32 height;
	u8 data[];
};

struct rvd_damage {
	u32 count;
	bool full;
	struct rvd_rect rects[RVD_MAX_DAMAGE];
};

struct rvd_vblank {
	spinlock_t lock;
	struct hrtimer timer;
	bool on;		/* the CRTC runs */
	bool ticking;		/* DRM wants vblanks, so the timer runs */
	bool vrr;
	bool standby;
	bool anchored;
	u32 refresh_num;
	u32 refresh_den;
	u64 nominal;		/* period, ns in 32.32 fixed point */
	u64 period;		/* nominal with the rate trim */
	u64 vrr_ns;		/* longest wait for a flip with VRR */
	/* The grid: a vblank is due at grid_ns + grid_frac / 2^32 + n periods. */
	u64 grid_ns;
	u32 grid_frac;
	u64 tick_ns;		/* the last vblank */
	u64 wake_ns;		/* when the timer fires */
	u32 count;
	s32 rate_ppb;
	s64 slew;
	u32 max_slew;
	u64 anchor_ns;
	/* statistics, since the display was plugged in */
	u64 ticks;
	u64 missed;
	u64 late_sum;
	u64 late_max;
};

/* The flip DRM waits for; under dev->event_lock. */
struct rvd_flip {
	struct drm_pending_vblank_event *event;
	struct rvd_fb *old_fb;	/* goes back to the compositor; kept by the commit */
	u32 hold;		/* vblanks it may still be delayed */
	u32 armed;		/* rvd_vblank::count then: only a later vblank counts */
};

/* What the compositor shows on a slot, whether or not a display is plugged in. */
struct rvd_scanout {
	bool active;
	bool vrr;
	u32 mode_width;
	u32 mode_height;
	u32 refresh_num;
	u32 refresh_den;
	u32 colorspace;
	u32 max_bpc;
	struct rvd_hdr_metadata hdr;
	struct rvd_frame *frame;	/* the newest one */
	u64 state_serial;
	/* cursor plane */
	bool cursor_visible;
	bool hotspot_valid;
	s32 cursor_x, cursor_y;
	s32 hot_x, hot_y;
	u64 cursor_ns;
	u64 cursor_serial;
	struct rvd_image *image;
	/* colour pipeline */
	u64 color_serial;
	struct drm_property_blob *degamma;
	struct drm_property_blob *ctm;
	struct drm_property_blob *gamma;
};

/* CRC of the picture on the screen, for tests. pending is under slot->lock. */
struct rvd_crc_job {
	struct rvd_frame *frame;
	struct rvd_image *image;	/* NULL: no cursor */
	s32 cursor_x, cursor_y;
	struct drm_property_blob *degamma, *ctm, *gamma;	/* NULL: none */
	u32 first, count;		/* shown from this vblank to that one */
	bool gap;			/* another picture before it was never computed */
};

struct rvd_crc {
	struct work_struct work;
	bool enabled;
	bool queued;
	bool lost;			/* a picture came while pending was taken */
	struct rvd_crc_job pending;
	/* the work's */
	struct rvd_crc_job last;
	u32 value;
	bool valid;
};

struct rvd_plane {
	struct drm_plane base;
};

struct rvd_slot {
	struct rvd_device *rvd;
	u32 index;
	struct drm_plane *primary;
	struct drm_plane *cursor;
	struct drm_crtc crtc;
	struct drm_encoder encoder;
	struct drm_connector connector;
	struct work_struct replug;

	spinlock_t lock;
	struct rvd_display *display;
	struct rvd_scanout scan;
	u64 frame_serial;
	/*
	 * Whom the compositor may still show a picture for: it does not know yet
	 * that this owner's display is gone.
	 */
	bool stale;
	bool probed;		/* the compositor saw the current display */
	u32 last_config;	/* hash of what it could read */
	bool hide;		/* report one disconnect before the display */
	kuid_t last_uid;
	u8 last_identity[RVD_IDENTITY_LEN];

	struct rvd_flip flip;
	struct rvd_vblank vblank;
	struct rvd_crc crc;
};

#define crtc_to_slot(c) container_of(c, struct rvd_slot, crtc)
#define connector_to_slot(c) container_of(c, struct rvd_slot, connector)

struct rvd_user {
	struct list_head link;
	kuid_t uid;
	u32 displays;
	u32 tokens;
	u64 refilled_ns;
};

struct rvd_display {
	struct kref ref;
	struct rvd_slot *slot;
	u32 id;
	u64 generation;
	u8 identity[RVD_IDENTITY_LEN];
	char name[RVD_NAME_LEN];
	kuid_t uid;
	struct rvd_user *user;
	struct delayed_work grace;
	wait_queue_head_t wait;

	/* rvd->lock */
	bool owned;
	bool plugged;
	u64 grace_end_ns;

	/* config */
	struct mutex config;
	struct rvd_mode *modes;
	u32 mode_count;
	u32 config_hash;
	const struct drm_edid *edid;
	u32 width_mm;
	u32 height_mm;

	/* Read without a lock. */
	u32 flags;
	u32 grace_ms;
	u32 hold_vblanks;
	u32 vrr_min_mhz;
	u32 max_bpc;

	/* slot->lock */
	bool gone;
	bool blocked;		/* until the slot's last owner's picture is off */
	struct rvd_frame *frame;	/* ready */
	bool frame_seen;
	struct rvd_frame *next;		/* RVD_DISPLAY_AT_VBLANK: ready at its vblank */
	bool next_ready;
	bool modeset;
	struct rvd_damage damage;
	u64 dropped;
	struct rvd_frame *held[RVD_MAX_HELD];
	u64 seen_state;
	u64 seen_cursor;
	struct {
		u64 on, hotplug, probe, modeset, frame, acquire;
	} times;
	struct rvd_stats stats;
};

struct rvd_device {
	struct drm_device drm;
	struct mutex lock;
	bool dead;
	u32 next_id;
	u64 next_generation;
	atomic64_t next_fb;
	atomic_t files;		/* open files of the DRM device */
	struct list_head users;
	struct workqueue_struct *commits;
	struct workqueue_struct *grace;
	struct rvd_slot slots[RVD_SLOTS];
};

#define to_rvd(dev) container_of(dev, struct rvd_device, drm)

struct rvd_crtc_state {
	struct drm_crtc_state base;
	/* What the vblank timer runs at */
	u32 refresh_num;
	u32 refresh_den;
	/* Made before the commit can no longer fail, gone after it. */
	struct rvd_frame *frame;
	struct rvd_image *image;
	struct iosys_map cursor_map;
	struct drm_gem_object *cursor_obj;	/* mapped at cursor_map */
	bool handed_over;
};

#define to_rvd_crtc_state(s) container_of(s, struct rvd_crtc_state, base)

static inline struct rvd_frame *rvd_frame_get(struct rvd_frame *frame)
{
	kref_get(&frame->ref);
	return frame;
}

static inline struct rvd_image *rvd_image_get(struct rvd_image *image)
{
	kref_get(&image->ref);
	return image;
}

static inline bool rvd_display_has(const struct rvd_display *display, u32 flag)
{
	return READ_ONCE(display->flags) & flag;
}

/* rvd_drv.c */
extern bool rvd_cursor_hotspot;
extern u32 rvd_user_displays;
extern bool rvd_linear_only;

/* rvd_display.c */
extern const struct file_operations rvd_control_fops;
void rvd_display_put(struct rvd_display *display);
struct rvd_frame *rvd_frame_alloc(void);
struct rvd_display *rvd_slot_display(struct rvd_slot *slot);
void rvd_unplug_all(struct rvd_device *rvd);
void rvd_free_users(struct rvd_device *rvd);
void rvd_frame_put(struct rvd_frame *frame);
void rvd_image_put(struct rvd_image *image);
void rvd_damage_add(struct rvd_damage *damage, const struct rvd_damage *more);
void rvd_display_vblank(struct rvd_slot *slot);
/* Make a frame the slot's newest and hand it to its display. */
void rvd_slot_publish(struct rvd_slot *slot, struct rvd_frame *frame,
		      const struct rvd_damage *damage, bool modeset);

/* rvd_kms.c */
int rvd_kms_init(struct rvd_device *rvd);
void rvd_kms_fini(struct rvd_device *rvd);
void rvd_kms_forget(struct rvd_device *rvd);
void rvd_hotplug(struct rvd_slot *slot);
int rvd_mode_timings(const struct rvd_mode *mode, struct drm_display_mode *out);
bool rvd_flip_vblank(struct rvd_slot *slot, u32 count);

/* rvd_vblank.c */
void rvd_vblank_init(struct rvd_slot *slot);
void rvd_vblank_start(struct rvd_slot *slot, u32 refresh_num, u32 refresh_den);
void rvd_vblank_stop(struct rvd_slot *slot);
void rvd_vblank_reset(struct rvd_slot *slot);
void rvd_vblank_flip_pending(struct rvd_slot *slot);
void rvd_vblank_config(struct rvd_slot *slot, bool vrr, u32 vrr_min_mhz, bool standby);
u64 rvd_vblank_next(struct rvd_slot *slot);
int rvd_vblank_phase(struct rvd_slot *slot, struct rvd_phase *phase);
int rvd_enable_vblank(struct drm_crtc *crtc);
void rvd_disable_vblank(struct drm_crtc *crtc);
u32 rvd_get_vblank_counter(struct drm_crtc *crtc);
bool rvd_get_vblank_timestamp(struct drm_crtc *crtc, int *max_error,
			      ktime_t *time, bool in_irq);

/* rvd_gem.c */
struct drm_gem_object *rvd_gem_prime_import(struct drm_device *dev,
					    struct dma_buf *dma_buf);
int rvd_dumb_create(struct drm_file *file, struct drm_device *dev,
		    struct drm_mode_create_dumb *args);
struct drm_framebuffer *rvd_fb_create(struct drm_device *dev, struct drm_file *file,
				      const struct drm_format_info *info,
				      const struct drm_mode_fb_cmd2 *cmd);
int rvd_fb_export(struct rvd_fb *fb, struct dma_buf *out[RVD_MAX_PLANES]);
bool rvd_fb_imported(const struct drm_framebuffer *fb);
bool rvd_modifier_known(u64 modifier);
int rvd_gem_begin_read(struct drm_gem_object *obj);
void rvd_gem_end_read(struct drm_gem_object *obj);

/* rvd_crc.c */
void rvd_crc_fini(struct rvd_slot *slot);
void rvd_crc_init(struct rvd_slot *slot);
void rvd_crc_vblank(struct rvd_slot *slot, u32 count);
#ifdef CONFIG_DEBUG_FS
int rvd_set_crc_source(struct drm_crtc *crtc, const char *source);
int rvd_verify_crc_source(struct drm_crtc *crtc, const char *source, size_t *count);
const char *const *rvd_get_crc_sources(struct drm_crtc *crtc, size_t *count);
#endif

#endif

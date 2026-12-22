// SPDX-License-Identifier: GPL-2.0-only
/*
 * Displays: the control node, the display files, and the handover of frames.
 *
 * Plugging a display in or out touches only this file's state and sends one
 * hotplug event. Neither takes a modeset lock or waits for the compositor.
 */
#include <linux/anon_inodes.h>
#include <linux/capability.h>
#include <linux/cred.h>
#include <linux/dma-buf.h>
#include <linux/dma-resv.h>
#include <linux/file.h>
#include <linux/fs.h>
#include <linux/jhash.h>
#include <linux/module.h>
#include <linux/nospec.h>
#include <linux/poll.h>
#include <linux/slab.h>
#include <linux/sync_file.h>
#include <linux/uaccess.h>

#include <drm/drm_drv.h>
#include <drm/drm_edid.h>
#include <drm/drm_file.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_ioctl.h>
#include <drm/drm_print.h>

#include "rvd_drv.h"

#define USER_BURST		64
#define USER_REFILL_NS		(NSEC_PER_SEC / 50)

/* References */

static void frame_free(struct kref *ref)
{
	struct rvd_frame *frame = container_of(ref, struct rvd_frame, ref);

	if (frame->fb)
		drm_framebuffer_put(frame->fb);
	dma_fence_put(frame->fence);
	kfree(frame);
}

struct rvd_frame *rvd_frame_alloc(void)
{
	struct rvd_frame *frame = kzalloc(sizeof(*frame), GFP_KERNEL);

	if (frame)
		kref_init(&frame->ref);
	return frame;
}

/* Frees framebuffers, so never call it with interrupts off. */
void rvd_frame_put(struct rvd_frame *frame)
{
	if (frame)
		kref_put(&frame->ref, frame_free);
}

static void image_free(struct kref *ref)
{
	kvfree(container_of(ref, struct rvd_image, ref));
}

void rvd_image_put(struct rvd_image *image)
{
	if (image)
		kref_put(&image->ref, image_free);
}

static void display_free(struct kref *ref)
{
	struct rvd_display *display = container_of(ref, struct rvd_display, ref);
	struct drm_device *drm = &display->slot->rvd->drm;

	drm_edid_free(display->edid);
	kfree(display->modes);
	mutex_destroy(&display->config);
	kfree(display);
	drm_dev_put(drm);
}

void rvd_display_put(struct rvd_display *display)
{
	if (display)
		kref_put(&display->ref, display_free);
}

/* The display plugged into a slot, with a reference, or NULL */
struct rvd_display *rvd_slot_display(struct rvd_slot *slot)
{
	struct rvd_display *display;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	display = slot->display;
	if (display)
		kref_get(&display->ref);
	spin_unlock_irqrestore(&slot->lock, flags);
	return display;
}

/* Users: a share of the slots, and a limit on how often they change */

static struct rvd_user *user_get(struct rvd_device *rvd, kuid_t uid)
{
	struct rvd_user *user;

	lockdep_assert_held(&rvd->lock);
	list_for_each_entry(user, &rvd->users, link)
		if (uid_eq(user->uid, uid))
			return user;

	user = kzalloc(sizeof(*user), GFP_KERNEL);
	if (!user)
		return NULL;
	user->uid = uid;
	user->tokens = USER_BURST;
	user->refilled_ns = ktime_get_ns();
	list_add(&user->link, &rvd->users);
	return user;
}

static void user_refill(struct rvd_user *user)
{
	u64 more = div_u64(ktime_get_ns() - user->refilled_ns, USER_REFILL_NS);

	if (user->tokens + more >= USER_BURST) {
		user->tokens = USER_BURST;
		user->refilled_ns = ktime_get_ns();
	} else {
		user->tokens += more;
		user->refilled_ns += more * USER_REFILL_NS;
	}
}

/* Forget users without displays once they could start afresh anyway. */
static void users_prune(struct rvd_device *rvd)
{
	struct rvd_user *user, *next;

	list_for_each_entry_safe(user, next, &rvd->users, link) {
		if (user->displays)
			continue;
		user_refill(user);
		if (user->tokens == USER_BURST) {
			list_del(&user->link);
			kfree(user);
		}
	}
}

void rvd_free_users(struct rvd_device *rvd)
{
	struct rvd_user *user, *next;

	list_for_each_entry_safe(user, next, &rvd->users, link)
		kfree(user);
	INIT_LIST_HEAD(&rvd->users);
}

/* Damage */

static bool rect_contains(const struct rvd_rect *outer, const struct rvd_rect *inner)
{
	return outer->x1 <= inner->x1 && outer->y1 <= inner->y1 &&
	       outer->x2 >= inner->x2 && outer->y2 >= inner->y2;
}

static void rect_grow(struct rvd_rect *rect, const struct rvd_rect *more)
{
	rect->x1 = min(rect->x1, more->x1);
	rect->y1 = min(rect->y1, more->y1);
	rect->x2 = max(rect->x2, more->x2);
	rect->y2 = max(rect->y2, more->y2);
}

void rvd_damage_add(struct rvd_damage *damage, const struct rvd_damage *more)
{
	u32 i, j;

	if (more->full) {
		damage->full = true;
		damage->count = 0;
	}
	if (damage->full)
		return;

	for (i = 0; i < more->count; i++) {
		const struct rvd_rect *rect = &more->rects[i];

		for (j = 0; j < damage->count; j++) {
			if (rect_contains(&damage->rects[j], rect))
				break;
			if (rect_contains(rect, &damage->rects[j])) {
				damage->rects[j] = *rect;
				break;
			}
		}
		if (j < damage->count)
			continue;
		if (damage->count < RVD_MAX_DAMAGE)
			damage->rects[damage->count++] = *rect;
		else
			rect_grow(&damage->rects[RVD_MAX_DAMAGE - 1], rect);
	}
}

/* Frames, from the commit side */

/* Make the waiting frame the ready one. Returns a frame to put. */
static struct rvd_frame *promote(struct rvd_display *display)
{
	struct rvd_frame *old = display->frame;

	if (!display->next || !display->next_ready)
		return NULL;
	if (old && !display->frame_seen) {
		display->dropped++;
		display->stats.dropped++;
	}
	display->frame = display->next;
	display->frame_seen = false;
	display->next = NULL;
	display->next_ready = false;
	return old;
}

static bool wants_wake(struct rvd_display *display)
{
	return !rvd_display_has(display, RVD_DISPLAY_STANDBY);
}

void rvd_slot_publish(struct rvd_slot *slot, struct rvd_frame *frame,
		      const struct rvd_damage *damage, bool modeset)
{
	struct rvd_frame *old[4] = {};
	struct rvd_display *display;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	frame->id = ++slot->frame_serial;
	frame->publish_ns = ktime_get_ns();
	old[0] = slot->scan.frame;
	slot->scan.frame = rvd_frame_get(frame);

	display = slot->display;
	if (display && !display->blocked) {
		if (!display->times.frame)
			display->times.frame = frame->publish_ns;
		display->stats.frames++;
		display->modeset |= modeset;
		rvd_damage_add(&display->damage, damage);
		old[1] = promote(display);
		if (display->next) {
			display->dropped++;
			display->stats.dropped++;
			old[2] = display->next;
			display->next = NULL;
		}
		display->next = rvd_frame_get(frame);
		display->next_ready = !rvd_display_has(display, RVD_DISPLAY_AT_VBLANK);
		if (display->next_ready) {
			old[3] = promote(display);
			if (wants_wake(display))
				wake_up_interruptible_poll(&display->wait,
							   EPOLLIN | EPOLLRDNORM);
		}
	}
	spin_unlock_irqrestore(&slot->lock, flags);

	for (int i = 0; i < ARRAY_SIZE(old); i++)
		rvd_frame_put(old[i]);
}

/* A flip completed: RVD_DISPLAY_AT_VBLANK frames become ready. Interrupts are off. */
void rvd_display_vblank(struct rvd_slot *slot)
{
	struct rvd_display *display;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	display = slot->display;
	if (display && display->next && !display->next_ready) {
		display->next_ready = true;
		if (wants_wake(display))
			wake_up_interruptible_poll(&display->wait, EPOLLIN | EPOLLRDNORM);
	}
	spin_unlock_irqrestore(&slot->lock, flags);
}

/* Plugging in and out */

/* Take the monitor out of its slot. The caller sends the hotplug event. */
static void display_unplug(struct rvd_display *display)
{
	struct rvd_slot *slot = display->slot;
	struct rvd_frame *frame, *next;
	unsigned long flags;
	bool vrr;

	lockdep_assert_held(&slot->rvd->lock);
	if (!display->plugged)
		return;
	display->plugged = false;
	/* grace_expired() may be the caller; then it is not pending any more. */
	if (!display->owned && cancel_delayed_work(&display->grace))
		rvd_display_put(display);
	display->user->displays--;
	display->user = NULL;

	spin_lock_irqsave(&slot->lock, flags);
	slot->display = NULL;
	slot->stale |= slot->probed;
	slot->probed = false;
	slot->hide = false;
	if (!display->blocked) {
		slot->last_uid = display->uid;
		memcpy(slot->last_identity, display->identity, RVD_IDENTITY_LEN);
		slot->last_config = display->config_hash;
	}
	display->gone = true;
	frame = display->frame;
	next = display->next;
	display->frame = NULL;
	display->next = NULL;
	vrr = slot->scan.vrr;
	spin_unlock_irqrestore(&slot->lock, flags);

	/* The compositor turns the output off at its normal pace. */
	rvd_vblank_config(slot, vrr, 0, false);
	wake_up_all(&display->wait);
	rvd_frame_put(frame);
	rvd_frame_put(next);
	rvd_display_put(display);
}

static bool identity_set(const u8 *identity)
{
	return memchr_inv(identity, 0, RVD_IDENTITY_LEN);
}

static bool slot_was_owned_by(const struct rvd_slot *slot, const struct rvd_display *display)
{
	return identity_set(display->identity) && uid_eq(slot->last_uid, display->uid) &&
	       !memcmp(slot->last_identity, display->identity, RVD_IDENTITY_LEN);
}

static struct rvd_slot *slot_pick(struct rvd_device *rvd, const struct rvd_display *display,
				  u32 wanted, bool exact)
{
	struct rvd_slot *slot, *stale = NULL, *evict = NULL;
	u32 i, start = 0;

	lockdep_assert_held(&rvd->lock);
	if (wanted) {
		slot = &rvd->slots[wanted - 1];
		if (!slot->display)
			return slot;
		if (exact)
			return ERR_PTR(-EBUSY);
	}
	if (identity_set(display->identity)) {
		for (i = 0; i < RVD_SLOTS; i++) {
			slot = &rvd->slots[i];
			if (!slot->display && slot_was_owned_by(slot, display))
				return slot;
		}
		/* The same connector even after the module was reloaded */
		start = jhash(display->identity, RVD_IDENTITY_LEN, 0) % RVD_SLOTS;
	}
	for (i = 0; i < RVD_SLOTS; i++) {
		slot = &rvd->slots[(start + i) % RVD_SLOTS];
		if (slot->display) {
			if (!slot->display->owned &&
			    (!evict || slot->display->grace_end_ns < evict->display->grace_end_ns))
				evict = slot;
			continue;
		}
		if (!READ_ONCE(slot->stale) && !READ_ONCE(slot->scan.active))
			return slot;
		stale = stale ?: slot;
	}
	if (stale)
		return stale;
	if (evict) {
		/* A display nobody owns must not keep a live client out. */
		display_unplug(evict->display);
		return evict;
	}
	return ERR_PTR(-ENOSPC);
}

static void display_plug(struct rvd_display *display, struct rvd_slot *slot, u64 now)
{
	/* The compositor has to notice when anything it could read is different. */
	bool same = slot_was_owned_by(slot, display) &&
		    slot->last_config == display->config_hash;
	unsigned long flags;

	lockdep_assert_held(&slot->rvd->lock);
	display->slot = slot;
	display->plugged = true;
	kref_get(&display->ref);
	rvd_vblank_reset(slot);

	spin_lock_irqsave(&slot->lock, flags);
	display->times.on = now;
	if (!same) {
		/*
		 * The compositor may still show the last owner's picture, and may
		 * not have seen its monitor go. Make it, and hand nothing over
		 * until it set a mode for this one.
		 */
		slot->hide = slot->stale;
		display->blocked = slot->scan.active;
	} else if (slot->scan.active && slot->scan.frame) {
		/* Off and on again before the compositor acted: no need to wait. */
		display->frame = rvd_frame_get(slot->scan.frame);
		display->damage.full = true;
		display->modeset = true;
		display->times.frame = now;
		wake_up_interruptible_poll(&display->wait, EPOLLIN | EPOLLRDNORM);
	}
	slot->probed = false;
	slot->scan.state_serial++;
	display->seen_state = slot->scan.state_serial;
	display->seen_cursor = display->blocked ? slot->scan.cursor_serial : 0;
	slot->display = display;
	spin_unlock_irqrestore(&slot->lock, flags);
}

static void send_hotplug(struct rvd_display *display)
{
	struct rvd_slot *slot = display->slot;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	display->times.hotplug = ktime_get_ns();
	spin_unlock_irqrestore(&slot->lock, flags);
	rvd_hotplug(slot);
}

static void grace_expired(struct work_struct *work)
{
	struct rvd_display *display =
		container_of(to_delayed_work(work), struct rvd_display, grace);
	struct rvd_slot *slot = display->slot;
	bool unplug;

	mutex_lock(&slot->rvd->lock);
	unplug = display->plugged && !display->owned;
	if (unplug)
		display_unplug(display);
	mutex_unlock(&slot->rvd->lock);
	if (unplug)
		rvd_hotplug(slot);
	rvd_display_put(display);
}

/* The module goes away or the device was unbound. */
void rvd_unplug_all(struct rvd_device *rvd)
{
	mutex_lock(&rvd->lock);
	rvd->dead = true;
	for (u32 i = 0; i < RVD_SLOTS; i++) {
		struct rvd_display *display = rvd->slots[i].display;

		if (display)
			display_unplug(display);
	}
	mutex_unlock(&rvd->lock);
	/* An expiry that waited for the lock */
	flush_workqueue(rvd->grace);
}

/* What userspace sends */

static int check_refresh(u32 num, u32 den)
{
	u64 mhz;

	if (!num || !den)
		return -EINVAL;
	mhz = div_u64((u64)num * 1000, den);
	return mhz >= RVD_MIN_REFRESH_MHZ && mhz <= RVD_MAX_REFRESH_MHZ ? 0 : -EINVAL;
}

static struct rvd_mode *copy_modes(u64 ptr, u32 count)
{
	struct drm_display_mode timings;
	struct rvd_mode *modes;
	u32 i, preferred = 0;

	if (!count || count > RVD_MAX_MODES)
		return ERR_PTR(-EINVAL);
	modes = memdup_array_user(u64_to_user_ptr(ptr), count, sizeof(*modes));
	if (IS_ERR(modes))
		return modes;
	for (i = 0; i < count; i++) {
		const struct rvd_mode *mode = &modes[i];

		if (mode->flags & ~RVD_MODE_PREFERRED || mode->reserved ||
		    mode->width < RVD_MIN_SIZE || mode->width > RVD_MAX_SIZE ||
		    mode->height < RVD_MIN_SIZE || mode->height > RVD_MAX_SIZE ||
		    check_refresh(mode->refresh_num, mode->refresh_den) ||
		    rvd_mode_timings(mode, &timings)) {
			kfree(modes);
			return ERR_PTR(-EINVAL);
		}
		preferred += mode->flags & RVD_MODE_PREFERRED;
	}
	if (preferred > 1) {
		kfree(modes);
		return ERR_PTR(-EINVAL);
	}
	return modes;
}

/* NULL without an EDID */
static const struct drm_edid *copy_edid(u64 ptr, u32 len)
{
	const struct drm_edid *edid;
	void *raw;

	if (!ptr && !len)
		return NULL;
	if (!len || len > RVD_MAX_EDID || len % 128)
		return ERR_PTR(-EINVAL);
	raw = memdup_user(u64_to_user_ptr(ptr), len);
	if (IS_ERR(raw))
		return raw;
	edid = drm_edid_alloc(raw, len);
	kfree(raw);
	if (!edid)
		return ERR_PTR(-ENOMEM);
	if (!drm_edid_valid(edid)) {
		drm_edid_free(edid);
		return ERR_PTR(-EINVAL);
	}
	return edid;
}

/* Everything a compositor can read about the monitor */
static u32 config_hash(const struct rvd_display *display)
{
	const u32 rest[] = {
		display->width_mm, display->height_mm, display->max_bpc,
		display->flags & (RVD_DISPLAY_HDR | RVD_DISPLAY_VRR),
	};
	const struct edid *raw = drm_edid_raw(display->edid);
	u32 hash = jhash(rest, sizeof(rest), 0);

	hash = jhash(display->modes, display->mode_count * sizeof(*display->modes), hash);
	if (raw)
		hash = jhash(raw, (raw->extensions + 1) * EDID_LENGTH, hash);
	return hash;
}

static bool vrr_min_ok(u32 mhz)
{
	return !mhz || (mhz >= RVD_MIN_REFRESH_MHZ && mhz <= RVD_MAX_REFRESH_MHZ);
}

static bool bpc_ok(u32 bpc)
{
	return !bpc || (bpc >= 8 && bpc <= RVD_MAX_BPC);
}

static bool size_ok(u32 width_mm, u32 height_mm)
{
	return width_mm <= U16_MAX && height_mm <= U16_MAX;
}

/*
 * File descriptors an ioctl returns. They are installed only after its result
 * was copied out, so a bad pointer leaks nothing.
 */
struct rvd_fds {
	u32 count;
	int fd[RVD_MAX_PLANES + 1];
	struct file *file[RVD_MAX_PLANES + 1];
};

/* Takes over the file reference, also on failure. */
static int fds_add(struct rvd_fds *fds, struct file *file)
{
	int fd = get_unused_fd_flags(O_CLOEXEC);

	if (fd < 0) {
		fput(file);
		return fd;
	}
	fds->fd[fds->count] = fd;
	fds->file[fds->count++] = file;
	return fd;
}

static void fds_finish(struct rvd_fds *fds, bool install)
{
	for (u32 i = 0; i < fds->count; i++) {
		if (install) {
			fd_install(fds->fd[i], fds->file[i]);
		} else {
			put_unused_fd(fds->fd[i]);
			fput(fds->file[i]);
		}
	}
	fds->count = 0;
}

struct rvd_ioctl {
	unsigned int cmd;
	int (*func)(void *context, void *arg, struct rvd_fds *fds);
};

#define RVD_IOCTL(c, f) [_IOC_NR(c)] = { .cmd = (c), .func = (f) }

/* Number and direction choose the ioctl; the size may be another version's. */
static long dispatch(const struct rvd_ioctl *table, unsigned int entries, void *context,
		     unsigned int cmd, unsigned long arg)
{
	union {
		struct rvd_info info;
		struct rvd_create create;
		struct rvd_list list;
		struct rvd_configure configure;
		struct rvd_state state;
		struct rvd_acquire acquire;
		struct rvd_export export;
		struct rvd_release release;
		struct rvd_cursor cursor;
		struct rvd_color color;
		struct rvd_stats stats;
		struct rvd_phase phase;
	} data;
	size_t usize = _IOC_SIZE(cmd), ksize;
	void __user *user = (void __user *)arg;
	const struct rvd_ioctl *ioctl;
	struct rvd_fds fds = {};
	int ret;

	if (_IOC_TYPE(cmd) != RVD_IOC_MAGIC || _IOC_NR(cmd) >= entries)
		return -ENOTTY;
	ioctl = &table[array_index_nospec(_IOC_NR(cmd), entries)];
	if (!ioctl->func || _IOC_DIR(cmd) != _IOC_DIR(ioctl->cmd))
		return -ENOTTY;
	ksize = _IOC_SIZE(ioctl->cmd);
	/* This is the first version: nobody has a smaller structure. */
	if (usize < ksize)
		return -EINVAL;

	memset(&data, 0, sizeof(data));
	if (_IOC_DIR(cmd) & _IOC_WRITE) {
		ret = copy_struct_from_user(&data, ksize, user, usize);
		if (ret)
			return ret;
	}
	ret = ioctl->func(context, &data, &fds);
	if (!ret && _IOC_DIR(cmd) & _IOC_READ) {
		if (copy_to_user(user, &data, ksize) ||
		    (usize > ksize && clear_user(user + ksize, usize - ksize)))
			ret = -EFAULT;
	}
	fds_finish(&fds, !ret);
	return ret;
}

/* Display files */

static int display_live(struct rvd_display *display)
{
	return READ_ONCE(display->gone) ? -ENODEV : 0;
}

static int ioctl_destroy(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	bool plugged;

	mutex_lock(&slot->rvd->lock);
	plugged = display->plugged;
	display_unplug(display);
	mutex_unlock(&slot->rvd->lock);
	if (!plugged)
		return -ENODEV;
	rvd_hotplug(slot);
	return 0;
}

static void wake_state(struct rvd_display *display)
{
	unsigned long flags;

	spin_lock_irqsave(&display->slot->lock, flags);
	display->slot->scan.state_serial++;
	spin_unlock_irqrestore(&display->slot->lock, flags);
	wake_up_interruptible_poll(&display->wait, EPOLLIN | EPOLLRDNORM | EPOLLPRI);
}

static void apply_vblank_config(struct rvd_display *display)
{
	struct rvd_slot *slot = display->slot;

	rvd_vblank_config(slot, READ_ONCE(slot->scan.vrr), READ_ONCE(display->vrr_min_mhz),
			  rvd_display_has(display, RVD_DISPLAY_STANDBY));
}

/* Frames held back during standby, and the picture on the screen, are news again. */
static void end_standby(struct rvd_display *display, u64 now)
{
	unsigned long flags;

	spin_lock_irqsave(&display->slot->lock, flags);
	memset(&display->times, 0, sizeof(display->times));
	display->times.on = now;
	if (display->frame && display->frame_seen) {
		display->frame_seen = false;
		display->damage.full = true;
		display->damage.count = 0;
	}
	if (display->frame)
		display->times.frame = now;
	spin_unlock_irqrestore(&display->slot->lock, flags);
}

static int ioctl_configure(void *context, void *arg, struct rvd_fds *fds)
{
	const u32 plugged_properties = RVD_DISPLAY_HDR | RVD_DISPLAY_VRR;
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_configure *in = arg;
	const struct drm_edid *edid = NULL;
	struct rvd_mode *modes = NULL;
	u64 now = ktime_get_ns();
	bool hotplug = false;
	unsigned long flags;
	u32 old_flags;

	if (in->mask & ~(RVD_CONFIGURE_MAX_BPC * 2 - 1) ||
	    in->options & ~RVD_CONFIGURE_REPLUG || in->pad ||
	    memchr_inv(in->reserved, 0, sizeof(in->reserved)))
		return -EINVAL;
	if ((in->mask & RVD_CONFIGURE_FLAGS && in->flags & ~RVD_DISPLAY_FLAGS) ||
	    (in->mask & RVD_CONFIGURE_GRACE && in->grace_ms > RVD_MAX_GRACE_MS) ||
	    (in->mask & RVD_CONFIGURE_HOLD && in->hold_vblanks > RVD_MAX_HOLD) ||
	    (in->mask & RVD_CONFIGURE_VRR_MIN && !vrr_min_ok(in->vrr_min_mhz)) ||
	    (in->mask & RVD_CONFIGURE_SIZE && !size_ok(in->width_mm, in->height_mm)) ||
	    (in->mask & RVD_CONFIGURE_MAX_BPC && !bpc_ok(in->max_bpc)))
		return -EINVAL;
	if (display_live(display))
		return -ENODEV;

	if (in->mask & RVD_CONFIGURE_MODES) {
		modes = copy_modes(in->modes_ptr, in->mode_count);
		if (IS_ERR(modes))
			return PTR_ERR(modes);
	}
	if (in->mask & RVD_CONFIGURE_EDID) {
		edid = copy_edid(in->edid_ptr, in->edid_len);
		if (IS_ERR(edid)) {
			kfree(modes);
			return PTR_ERR(edid);
		}
	}

	mutex_lock(&display->config);
	if (in->mask & RVD_CONFIGURE_MODES) {
		swap(display->modes, modes);
		display->mode_count = in->mode_count;
		hotplug = true;
	}
	if (in->mask & RVD_CONFIGURE_EDID) {
		swap(display->edid, edid);
		hotplug = true;
	}
	if (in->mask & RVD_CONFIGURE_SIZE) {
		display->width_mm = in->width_mm;
		display->height_mm = in->height_mm;
		hotplug = true;
	}
	if (in->mask & RVD_CONFIGURE_GRACE)
		WRITE_ONCE(display->grace_ms, in->grace_ms);
	if (in->mask & RVD_CONFIGURE_HOLD)
		WRITE_ONCE(display->hold_vblanks, in->hold_vblanks);
	if (in->mask & RVD_CONFIGURE_VRR_MIN)
		WRITE_ONCE(display->vrr_min_mhz, in->vrr_min_mhz);
	if (in->mask & RVD_CONFIGURE_MAX_BPC) {
		WRITE_ONCE(display->max_bpc, in->max_bpc);
		hotplug = true;
	}
	old_flags = display->flags;
	if (in->mask & RVD_CONFIGURE_FLAGS) {
		hotplug |= (old_flags ^ in->flags) & plugged_properties;
		if (old_flags & ~in->flags & RVD_DISPLAY_STANDBY)
			end_standby(display, now);
		WRITE_ONCE(display->flags, in->flags);
	}
	display->config_hash = config_hash(display);
	mutex_unlock(&display->config);
	kfree(modes);
	drm_edid_free(edid);

	apply_vblank_config(display);
	wake_state(display);

	if (in->options & RVD_CONFIGURE_REPLUG) {
		spin_lock_irqsave(&slot->lock, flags);
		if (slot->display == display)
			slot->hide = slot->probed;
		spin_unlock_irqrestore(&slot->lock, flags);
		hotplug = true;
	}
	if (hotplug)
		rvd_hotplug(slot);
	return 0;
}

static int ioctl_state(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_scanout *scan = &slot->scan;
	struct rvd_state *out = arg;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	if (display->gone) {
		spin_unlock_irqrestore(&slot->lock, flags);
		return -ENODEV;
	}
	out->serial = scan->state_serial;
	display->seen_state = scan->state_serial;
	out->display_flags = display->flags;
	out->generation = display->generation;
	if (!display->blocked && scan->mode_width) {
		out->flags = (scan->active ? RVD_STATE_ACTIVE : 0) |
			     (scan->vrr ? RVD_STATE_VRR : 0);
		out->mode_width = scan->mode_width;
		out->mode_height = scan->mode_height;
		out->refresh_num = scan->refresh_num;
		out->refresh_den = scan->refresh_den;
		out->max_bpc = scan->max_bpc;
		if (rvd_display_has(display, RVD_DISPLAY_HDR)) {
			out->colorspace = scan->colorspace;
			out->hdr = scan->hdr;
		}
		out->color_serial = scan->color_serial;
		out->cursor_serial = scan->cursor_serial;
	}
	out->on_ns = display->times.on;
	out->hotplug_ns = display->times.hotplug;
	out->probe_ns = display->times.probe;
	out->modeset_ns = display->times.modeset;
	out->first_frame_ns = display->times.frame;
	out->first_acquire_ns = display->times.acquire;
	spin_unlock_irqrestore(&slot->lock, flags);
	return 0;
}

static struct rvd_frame *held_find(struct rvd_display *display, u64 id, u32 *at)
{
	for (u32 i = 0; i < RVD_MAX_HELD; i++) {
		if (display->held[i] && display->held[i]->id == id) {
			*at = i;
			return display->held[i];
		}
	}
	return NULL;
}

static void frame_unhold(struct rvd_frame *frame)
{
	atomic_dec(&to_rvd_fb(frame->fb)->holders);
	rvd_frame_put(frame);
}

static int export_planes(struct rvd_frame *frame, s32 out[RVD_MAX_PLANES], struct rvd_fds *fds)
{
	struct dma_buf *dma_buf[RVD_MAX_PLANES] = {};
	int i, planes, ret = 0;

	planes = rvd_fb_export(to_rvd_fb(frame->fb), dma_buf);
	if (planes < 0)
		return planes;
	for (i = 0; i < planes; i++) {
		if (ret < 0) {
			dma_buf_put(dma_buf[i]);
			continue;
		}
		ret = fds_add(fds, dma_buf[i]->file);
		out[i] = ret;
	}
	return ret < 0 ? ret : planes;
}

/*
 * Without RVD_DISPLAY_TRANSFORM a linear buffer's crop becomes part of its
 * offset, so the consumer sees exactly the picture on the screen.
 */
static void fill_layout(const struct rvd_frame *frame, struct rvd_acquire *out, bool transform)
{
	const struct drm_framebuffer *fb = frame->fb;
	u32 x = frame->src.x1 >> 16, y = frame->src.y1 >> 16;

	out->width = fb->width;
	out->height = fb->height;
	out->fourcc = fb->format->format;
	out->num_planes = fb->format->num_planes;
	out->modifier = fb->modifier;
	for (u32 i = 0; i < out->num_planes; i++) {
		out->pitches[i] = fb->pitches[i];
		out->offsets[i] = fb->offsets[i];
	}
	if (rvd_fb_imported(fb)) {
		out->frame_flags |= RVD_FRAME_IMPORTED;
		if (!(fb->flags & DRM_MODE_FB_MODIFIERS)) {
			out->frame_flags |= RVD_FRAME_NO_MODIFIER;
			out->modifier = DRM_FORMAT_MOD_INVALID;
		}
	}
	out->src_x = frame->src.x1;
	out->src_y = frame->src.y1;
	out->src_w = drm_rect_width(&frame->src);
	out->src_h = drm_rect_height(&frame->src);
	if (!transform && fb->modifier == DRM_FORMAT_MOD_LINEAR) {
		out->offsets[0] += y * fb->pitches[0] + x * fb->format->cpp[0];
		out->width = out->src_w >> 16;
		out->height = out->src_h >> 16;
		out->src_x = 0;
		out->src_y = 0;
	}
	out->dst_x = frame->dst.x1;
	out->dst_y = frame->dst.y1;
	out->dst_w = drm_rect_width(&frame->dst);
	out->dst_h = drm_rect_height(&frame->dst);
	out->rotation = frame->rotation;
}

/* Damage relative to the picture that fill_layout() describes */
static void fill_damage(const struct rvd_frame *frame, struct rvd_acquire *out,
			const struct rvd_damage *damage)
{
	s32 dx = (frame->src.x1 >> 16) - (out->src_x >> 16);
	s32 dy = (frame->src.y1 >> 16) - (out->src_y >> 16);

	if (damage->full)
		out->frame_flags |= RVD_FRAME_FULL_DAMAGE;
	out->damage_count = damage->count;
	for (u32 i = 0; i < damage->count; i++) {
		out->damage[i].x1 = damage->rects[i].x1 - dx;
		out->damage[i].y1 = damage->rects[i].y1 - dy;
		out->damage[i].x2 = damage->rects[i].x2 - dx;
		out->damage[i].y2 = damage->rects[i].y2 - dy;
	}
}

static int ioctl_acquire(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_acquire *out = arg;
	struct rvd_damage damage = {};
	struct rvd_frame *frame, *old;
	u32 in = out->flags, at;
	unsigned long flags;
	int ret = 0;
	u64 now;

	if (in & ~(RVD_ACQUIRE_EXPORT | RVD_ACQUIRE_REPEAT))
		return -EINVAL;
	memset(out, 0, sizeof(*out));
	for (u32 i = 0; i < RVD_MAX_PLANES; i++)
		out->fds[i] = -1;
	out->fence_fd = -1;

	spin_lock_irqsave(&slot->lock, flags);
	old = promote(display);
	frame = display->frame;
	for (at = 0; at < RVD_MAX_HELD && display->held[at]; at++)
		;
	if (display->gone)
		ret = -ENODEV;
	else if (!frame || (display->frame_seen && !(in & RVD_ACQUIRE_REPEAT)))
		ret = -EAGAIN;
	else if (at == RVD_MAX_HELD)
		ret = -EBUSY;
	if (ret) {
		spin_unlock_irqrestore(&slot->lock, flags);
		rvd_frame_put(old);
		return ret;
	}

	atomic_inc(&to_rvd_fb(frame->fb)->holders);
	/* One reference for held[], one for this call */
	display->held[at] = rvd_frame_get(rvd_frame_get(frame));
	if (display->frame_seen) {
		out->frame_flags |= RVD_FRAME_REPEATED;
	} else {
		u64 delay;

		now = ktime_get_ns();
		delay = now - frame->publish_ns;
		display->frame_seen = true;
		display->stats.acquired++;
		display->stats.acquire_delay_sum_ns += delay;
		display->stats.acquire_delay_max_ns =
			max_t(u64, display->stats.acquire_delay_max_ns, delay);
		if (!display->times.acquire)
			display->times.acquire = now;
		out->dropped = display->dropped;
		display->dropped = 0;
		if (display->modeset)
			out->frame_flags |= RVD_FRAME_MODESET;
		display->modeset = false;
		/* With a frame waiting for its vblank this includes that one's. */
		damage = display->damage;
		if (!display->next)
			memset(&display->damage, 0, sizeof(display->damage));
	}
	spin_unlock_irqrestore(&slot->lock, flags);
	rvd_frame_put(old);

	out->frame_id = frame->id;
	out->generation = display->generation;
	out->buffer_id = to_rvd_fb(frame->fb)->id;
	out->commit_ns = frame->commit_ns;
	out->publish_ns = frame->publish_ns;
	out->vblank_ns = frame->vblank_ns;
	out->mode_width = frame->mode_width;
	out->mode_height = frame->mode_height;
	out->refresh_mhz = frame->refresh_mhz;
	out->colorspace = frame->colorspace;
	out->max_bpc = frame->max_bpc;
	out->color_serial = frame->color_serial;
	out->hdr = frame->hdr;
	fill_layout(frame, out, rvd_display_has(display, RVD_DISPLAY_TRANSFORM));
	fill_damage(frame, out, &damage);

	if (frame->fence && !dma_fence_is_signaled(frame->fence)) {
		struct sync_file *sync = sync_file_create(frame->fence);

		ret = sync ? fds_add(fds, sync->file) : -ENOMEM;
		if (ret >= 0) {
			out->fence_fd = ret;
			out->frame_flags |= RVD_FRAME_FENCED;
		}
	}
	if (ret >= 0 && in & RVD_ACQUIRE_EXPORT)
		ret = export_planes(frame, out->fds, fds);

	if (ret < 0) {
		spin_lock_irqsave(&slot->lock, flags);
		old = display->held[at] == frame ? frame : NULL;
		if (old)
			display->held[at] = NULL;
		spin_unlock_irqrestore(&slot->lock, flags);
		if (old)
			frame_unhold(old);
	}
	rvd_frame_put(frame);
	return min(ret, 0);
}

static int ioctl_export(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_export *io = arg;
	struct rvd_frame *frame;
	unsigned long flags;
	int ret;
	u32 at;

	if (io->flags || memchr_inv(io->reserved, 0, sizeof(io->reserved)))
		return -EINVAL;
	spin_lock_irqsave(&display->slot->lock, flags);
	frame = held_find(display, io->frame_id, &at);
	if (frame)
		rvd_frame_get(frame);
	spin_unlock_irqrestore(&display->slot->lock, flags);
	if (!frame)
		return -ENOENT;

	for (at = 0; at < RVD_MAX_PLANES; at++)
		io->fds[at] = -1;
	ret = export_planes(frame, io->fds, fds);
	rvd_frame_put(frame);
	if (ret < 0)
		return ret;
	io->num_planes = ret;
	return 0;
}

/* The compositor's GPU driver waits for this fence before it writes the buffer. */
static int add_read_fence(struct drm_framebuffer *fb, struct dma_fence *fence)
{
	for (u32 i = 0; i < fb->format->num_planes; i++) {
		struct dma_resv *resv = fb->obj[i]->resv;
		int ret = dma_resv_lock_interruptible(resv, NULL);

		if (ret)
			return ret;
		ret = dma_resv_reserve_fences(resv, 1);
		if (!ret)
			dma_resv_add_fence(resv, fence, DMA_RESV_USAGE_READ);
		dma_resv_unlock(resv);
		if (ret)
			return ret;
	}
	return 0;
}

static int ioctl_release(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_release *io = arg;
	struct dma_fence *fence = NULL;
	struct rvd_frame *frame;
	unsigned long flags;
	int ret = 0;
	u32 at;

	if (io->flags || io->pad || memchr_inv(io->reserved, 0, sizeof(io->reserved)))
		return -EINVAL;
	io->status = 0;
	if (io->fence_fd >= 0) {
		fence = sync_file_get_fence(io->fence_fd);
		if (!fence)
			return -EINVAL;
	}

	spin_lock_irqsave(&slot->lock, flags);
	frame = held_find(display, io->frame_id, &at);
	if (frame)
		rvd_frame_get(frame);
	spin_unlock_irqrestore(&slot->lock, flags);
	if (!frame) {
		dma_fence_put(fence);
		return display_live(display) ?: -ENOENT;
	}
	/* The frame stays held until its fence is where the compositor's GPU looks. */
	if (fence)
		ret = add_read_fence(frame->fb, fence);
	dma_fence_put(fence);
	rvd_frame_put(frame);
	if (ret)
		return ret;

	spin_lock_irqsave(&slot->lock, flags);
	frame = held_find(display, io->frame_id, &at);
	if (frame) {
		display->held[at] = NULL;
		if (atomic64_read(&to_rvd_fb(frame->fb)->returned) != frame->returned) {
			io->status = RVD_RELEASE_OVERRUN;
			display->stats.overruns++;
		}
	}
	spin_unlock_irqrestore(&slot->lock, flags);
	if (!frame)
		return -ENOENT;
	frame_unhold(frame);
	return 0;
}

static int ioctl_cursor(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_scanout *scan = &slot->scan;
	struct rvd_image *image = NULL;
	struct rvd_cursor *io = arg;
	unsigned long flags;
	u32 room = io->image_len;
	int ret = 0;

	if (io->flags || memchr_inv(io->reserved, 0, sizeof(io->reserved)))
		return -EINVAL;
	io->image_len = 0;
	io->fourcc = DRM_FORMAT_ARGB8888;

	spin_lock_irqsave(&slot->lock, flags);
	if (display->gone) {
		spin_unlock_irqrestore(&slot->lock, flags);
		return -ENODEV;
	}
	display->seen_cursor = scan->cursor_serial;
	io->serial = scan->cursor_serial;
	io->image_serial = 0;
	io->visible = 0;
	if (!display->blocked && rvd_display_has(display, RVD_DISPLAY_CURSOR)) {
		io->visible = scan->cursor_visible;
		io->update_ns = scan->cursor_ns;
		io->x = scan->cursor_x;
		io->y = scan->cursor_y;
		io->hot_x = scan->hot_x;
		io->hot_y = scan->hot_y;
		io->hotspot_valid = scan->hotspot_valid;
		if (scan->image)
			image = rvd_image_get(scan->image);
	}
	spin_unlock_irqrestore(&slot->lock, flags);

	if (image) {
		u32 size = image->width * image->height * 4;

		io->image_serial = image->serial;
		io->width = image->width;
		io->height = image->height;
		io->pitch = image->width * 4;
		if (io->image_ptr && image->serial != io->known_image && room >= size) {
			if (copy_to_user(u64_to_user_ptr(io->image_ptr), image->data, size))
				ret = -EFAULT;
			io->image_len = size;
		}
		rvd_image_put(image);
	}
	return ret;
}

static int copy_lut(struct drm_property_blob *blob, u64 ptr, u32 *len)
{
	u32 room = *len, entries = blob ? blob->length / sizeof(struct drm_color_lut) : 0;

	BUILD_BUG_ON(sizeof(struct rvd_color_lut) != sizeof(struct drm_color_lut));
	*len = entries;
	if (!entries || !ptr || room < entries)
		return 0;
	return copy_to_user(u64_to_user_ptr(ptr), blob->data, blob->length) ? -EFAULT : 0;
}

static int ioctl_color(void *context, void *arg, struct rvd_fds *fds)
{
	struct drm_property_blob *degamma = NULL, *ctm = NULL, *gamma = NULL;
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_color *io = arg;
	unsigned long flags;
	int ret;

	if (io->flags || memchr_inv(io->reserved, 0, sizeof(io->reserved)))
		return -EINVAL;
	spin_lock_irqsave(&slot->lock, flags);
	if (display->gone) {
		spin_unlock_irqrestore(&slot->lock, flags);
		return -ENODEV;
	}
	io->serial = slot->scan.color_serial;
	if (!display->blocked) {
		if (slot->scan.degamma)
			degamma = drm_property_blob_get(slot->scan.degamma);
		if (slot->scan.ctm)
			ctm = drm_property_blob_get(slot->scan.ctm);
		if (slot->scan.gamma)
			gamma = drm_property_blob_get(slot->scan.gamma);
	}
	spin_unlock_irqrestore(&slot->lock, flags);

	ret = copy_lut(degamma, io->degamma_ptr, &io->degamma_len) ?:
	      copy_lut(gamma, io->gamma_ptr, &io->gamma_len);
	io->ctm_valid = !!ctm;
	memset(io->ctm, 0, sizeof(io->ctm));
	if (ctm) {
		BUILD_BUG_ON(sizeof(io->ctm) != sizeof(struct drm_color_ctm));
		memcpy(io->ctm, ctm->data, sizeof(io->ctm));
	}
	drm_property_blob_put(degamma);
	drm_property_blob_put(ctm);
	drm_property_blob_put(gamma);
	return ret;
}

static int ioctl_stats(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_display *display = context;
	struct rvd_slot *slot = display->slot;
	struct rvd_vblank *v = &slot->vblank;
	struct rvd_stats *out = arg;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	if (display->gone) {
		spin_unlock_irqrestore(&slot->lock, flags);
		return -ENODEV;
	}
	*out = display->stats;
	for (u32 i = 0; i < RVD_MAX_HELD; i++)
		out->held_now += !!display->held[i];
	spin_unlock_irqrestore(&slot->lock, flags);

	spin_lock_irqsave(&v->lock, flags);
	out->vblanks = v->ticks;
	out->vblanks_missed = v->missed;
	out->vblank_late_sum_ns = v->late_sum;
	out->vblank_late_max_ns = v->late_max;
	spin_unlock_irqrestore(&v->lock, flags);
	return 0;
}

static int ioctl_phase(void *context, void *arg, struct rvd_fds *fds)
{
	const u32 changes = RVD_PHASE_ANCHOR | RVD_PHASE_SHIFT | RVD_PHASE_RATE;
	struct rvd_display *display = context;
	struct rvd_phase *phase = arg;

	if (phase->flags & ~(RVD_PHASE_SET | changes) || phase->pad ||
	    (phase->flags & changes && !(phase->flags & RVD_PHASE_SET)) ||
	    memchr_inv(phase->reserved, 0, sizeof(phase->reserved)))
		return -EINVAL;
	if (phase->rate_ppb > RVD_MAX_RATE_PPB || phase->rate_ppb < -RVD_MAX_RATE_PPB)
		return -EINVAL;
	/* An anchor may be old or in the near future; a shift is a fraction of a second. */
	if (phase->flags & RVD_PHASE_ANCHOR && phase->anchor_ns > ktime_get_ns() + NSEC_PER_SEC)
		return -EINVAL;
	if (phase->flags & RVD_PHASE_SHIFT &&
	    (phase->shift_ns > (s64)NSEC_PER_SEC || phase->shift_ns < -(s64)NSEC_PER_SEC))
		return -EINVAL;
	if (display_live(display))
		return -ENODEV;
	return rvd_vblank_phase(display->slot, phase);
}

static const struct rvd_ioctl display_ioctls[] = {
	RVD_IOCTL(RVD_IOC_DESTROY, ioctl_destroy),
	RVD_IOCTL(RVD_IOC_CONFIGURE, ioctl_configure),
	RVD_IOCTL(RVD_IOC_STATE, ioctl_state),
	RVD_IOCTL(RVD_IOC_ACQUIRE, ioctl_acquire),
	RVD_IOCTL(RVD_IOC_EXPORT, ioctl_export),
	RVD_IOCTL(RVD_IOC_RELEASE, ioctl_release),
	RVD_IOCTL(RVD_IOC_CURSOR, ioctl_cursor),
	RVD_IOCTL(RVD_IOC_COLOR, ioctl_color),
	RVD_IOCTL(RVD_IOC_STATS, ioctl_stats),
	RVD_IOCTL(RVD_IOC_PHASE, ioctl_phase),
};

static long display_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	return dispatch(display_ioctls, ARRAY_SIZE(display_ioctls), file->private_data, cmd, arg);
}

static __poll_t display_poll(struct file *file, poll_table *wait)
{
	struct rvd_display *display = file->private_data;
	struct rvd_slot *slot = display->slot;
	unsigned long flags;
	__poll_t events = 0;

	poll_wait(file, &display->wait, wait);
	spin_lock_irqsave(&slot->lock, flags);
	if (display->gone) {
		events = EPOLLHUP | EPOLLERR;
	} else {
		if (wants_wake(display) && ((display->frame && !display->frame_seen) ||
					    (display->next && display->next_ready)))
			events |= EPOLLIN | EPOLLRDNORM;
		if (display->seen_state != slot->scan.state_serial ||
		    display->seen_cursor != slot->scan.cursor_serial)
			events |= EPOLLPRI;
	}
	spin_unlock_irqrestore(&slot->lock, flags);
	return events;
}

static int display_release(struct inode *inode, struct file *file)
{
	struct rvd_display *display = file->private_data;
	struct rvd_slot *slot = display->slot;
	struct rvd_device *rvd = slot->rvd;
	struct rvd_frame *held[RVD_MAX_HELD];
	unsigned long flags;
	bool unplug = false;
	u32 i;

	spin_lock_irqsave(&slot->lock, flags);
	memcpy(held, display->held, sizeof(held));
	memset(display->held, 0, sizeof(display->held));
	spin_unlock_irqrestore(&slot->lock, flags);
	for (i = 0; i < RVD_MAX_HELD; i++)
		if (held[i])
			frame_unhold(held[i]);

	mutex_lock(&rvd->lock);
	display->owned = false;
	if (display->plugged && display->grace_ms) {
		display->grace_end_ns = ktime_get_ns() + display->grace_ms * NSEC_PER_MSEC;
		kref_get(&display->ref);
		queue_delayed_work(rvd->grace, &display->grace,
				   msecs_to_jiffies(display->grace_ms));
	} else if (display->plugged) {
		display_unplug(display);
		unplug = true;
	}
	mutex_unlock(&rvd->lock);
	if (unplug)
		rvd_hotplug(slot);
	rvd_display_put(display);
	return 0;
}

static const struct file_operations display_fops = {
	.owner = THIS_MODULE,
	.unlocked_ioctl = display_ioctl,
	.compat_ioctl = compat_ptr_ioctl,
	.poll = display_poll,
	.release = display_release,
	.llseek = noop_llseek,
};

/* The control node */

static int ioctl_info(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_device *rvd = context;
	struct rvd_info *info = arg;

	info->abi_major = RVD_ABI_MAJOR;
	info->abi_minor = RVD_ABI_MINOR;
	info->features = RVD_FEATURE_FRAMES | RVD_FEATURE_CURSOR | RVD_FEATURE_HDR |
			 RVD_FEATURE_VRR | RVD_FEATURE_PLANE_TRANSFORM | RVD_FEATURE_COLOR |
			 RVD_FEATURE_EXPLICIT_SYNC | RVD_FEATURE_IMPORT_PASSTHROUGH |
			 RVD_FEATURE_REATTACH | RVD_FEATURE_PHASE |
			 (rvd_cursor_hotspot ? RVD_FEATURE_CURSOR_HOTSPOT : 0);
	info->max_displays = RVD_SLOTS;
	info->max_modes = RVD_MAX_MODES;
	info->max_edid_bytes = RVD_MAX_EDID;
	info->max_held_frames = RVD_MAX_HELD;
	info->max_width = RVD_MAX_SIZE;
	info->max_height = RVD_MAX_SIZE;
	info->min_refresh_mhz = RVD_MIN_REFRESH_MHZ;
	info->max_refresh_mhz = RVD_MAX_REFRESH_MHZ;
	info->max_cursor_size = RVD_MAX_CURSOR;
	info->max_damage_rects = RVD_MAX_DAMAGE;
	info->max_grace_ms = RVD_MAX_GRACE_MS;
	info->max_hold_vblanks = RVD_MAX_HOLD;
	info->drm_major = DRM_MAJOR;
	info->drm_minor = rvd->drm.primary->index;
	strscpy(info->driver_version, RVD_VERSION);
	return 0;
}

static int check_create(const struct rvd_create *in)
{
	const u32 flags = RVD_CREATE_EXACT_SLOT | RVD_CREATE_NO_REATTACH;

	if (in->flags & ~RVD_DISPLAY_FLAGS || in->create_flags & ~flags || in->pad ||
	    memchr_inv(in->reserved, 0, sizeof(in->reserved)))
		return -EINVAL;
	if (in->grace_ms > RVD_MAX_GRACE_MS || in->hold_vblanks > RVD_MAX_HOLD ||
	    in->slot > RVD_SLOTS || !vrr_min_ok(in->vrr_min_mhz) || !bpc_ok(in->max_bpc) ||
	    !size_ok(in->width_mm, in->height_mm))
		return -EINVAL;
	if (in->create_flags & RVD_CREATE_EXACT_SLOT && !in->slot)
		return -EINVAL;
	if (strnlen(in->name, RVD_NAME_LEN) == RVD_NAME_LEN)
		return -EINVAL;
	return 0;
}

static struct rvd_display *display_new(struct rvd_device *rvd, const struct rvd_create *in)
{
	const struct drm_edid *edid;
	struct rvd_display *display;
	struct rvd_mode *modes;

	modes = copy_modes(in->modes_ptr, in->mode_count);
	if (IS_ERR(modes))
		return ERR_CAST(modes);
	edid = copy_edid(in->edid_ptr, in->edid_len);
	if (IS_ERR(edid)) {
		kfree(modes);
		return ERR_CAST(edid);
	}
	display = kzalloc(sizeof(*display), GFP_KERNEL);
	if (!display) {
		drm_edid_free(edid);
		kfree(modes);
		return ERR_PTR(-ENOMEM);
	}

	kref_init(&display->ref);
	drm_dev_get(&rvd->drm);
	/* Any slot does until it is plugged in: it only names the device. */
	display->slot = &rvd->slots[0];
	mutex_init(&display->config);
	init_waitqueue_head(&display->wait);
	INIT_DELAYED_WORK(&display->grace, grace_expired);
	display->uid = current_euid();
	memcpy(display->identity, in->identity, RVD_IDENTITY_LEN);
	memcpy(display->name, in->name, RVD_NAME_LEN);
	display->modes = modes;
	display->mode_count = in->mode_count;
	display->edid = edid;
	display->width_mm = in->width_mm;
	display->height_mm = in->height_mm;
	display->flags = in->flags;
	display->grace_ms = in->grace_ms;
	display->hold_vblanks = in->hold_vblanks;
	display->vrr_min_mhz = in->vrr_min_mhz;
	display->max_bpc = in->max_bpc;
	display->config_hash = config_hash(display);
	return display;
}

/*
 * Give a display in its grace period to a new owner, configured as the new
 * owner asked. Returns whether the compositor has something to look at.
 */
static bool display_reattach(struct rvd_display *display, struct rvd_display *new, u64 now)
{
	struct rvd_slot *slot = display->slot;
	unsigned long flags;
	bool changed;

	mutex_lock(&display->config);
	changed = display->config_hash != new->config_hash;
	display->config_hash = new->config_hash;
	swap(display->modes, new->modes);
	swap(display->mode_count, new->mode_count);
	swap(display->edid, new->edid);
	display->width_mm = new->width_mm;
	display->height_mm = new->height_mm;
	WRITE_ONCE(display->flags, new->flags);
	WRITE_ONCE(display->grace_ms, new->grace_ms);
	WRITE_ONCE(display->hold_vblanks, new->hold_vblanks);
	WRITE_ONCE(display->vrr_min_mhz, new->vrr_min_mhz);
	WRITE_ONCE(display->max_bpc, new->max_bpc);
	mutex_unlock(&display->config);

	spin_lock_irqsave(&slot->lock, flags);
	memcpy(display->name, new->name, RVD_NAME_LEN);
	memset(&display->times, 0, sizeof(display->times));
	display->times.on = now;
	/* The new owner has seen nothing yet. */
	display->frame_seen = false;
	display->damage.full = true;
	display->damage.count = 0;
	display->dropped = 0;
	display->modeset = true;
	if (display->frame)
		display->times.frame = now;
	slot->scan.state_serial++;
	display->seen_state = slot->scan.state_serial;
	display->seen_cursor = 0;
	spin_unlock_irqrestore(&slot->lock, flags);

	rvd_vblank_reset(slot);
	apply_vblank_config(display);
	return changed;
}

static struct rvd_display *display_find(struct rvd_device *rvd, const struct rvd_display *like)
{
	if (!identity_set(like->identity))
		return NULL;
	for (u32 i = 0; i < RVD_SLOTS; i++) {
		struct rvd_display *display = rvd->slots[i].display;

		if (display && uid_eq(display->uid, like->uid) &&
		    !memcmp(display->identity, like->identity, RVD_IDENTITY_LEN))
			return display;
	}
	return NULL;
}

static int ioctl_create(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_device *rvd = context;
	struct rvd_create *io = arg;
	struct rvd_display *display, *old;
	struct rvd_slot *slot, *left = NULL, *picked = NULL;
	u64 now = ktime_get_ns();
	bool hotplug = true;
	struct rvd_user *user;
	struct file *file;
	int ret;

	ret = check_create(io);
	if (ret)
		return ret;
	display = display_new(rvd, io);
	if (IS_ERR(display))
		return PTR_ERR(display);

	mutex_lock(&rvd->lock);
	if (rvd->dead) {
		ret = -ENODEV;
		goto err_unlock;
	}
	users_prune(rvd);
	user = user_get(rvd, display->uid);
	if (!user) {
		ret = -ENOMEM;
		goto err_unlock;
	}
	user_refill(user);
	if (!user->tokens && !capable(CAP_SYS_ADMIN)) {
		ret = -EAGAIN;
		goto err_unlock;
	}
	user->tokens -= !!user->tokens;

	old = display_find(rvd, display);
	if (old && old->owned) {
		ret = -EEXIST;
		goto err_unlock;
	}
	if (old && io->create_flags & RVD_CREATE_NO_REATTACH) {
		left = old->slot;
		display_unplug(old);
		old = NULL;
	}

	if (old) {
		kref_get(&old->ref);
		file = anon_inode_getfile("[rubylight-display]", &display_fops, old,
					  O_RDWR | O_CLOEXEC);
		if (IS_ERR(file)) {
			ret = PTR_ERR(file);
			rvd_display_put(old);
			goto err_unlock;
		}
		if (cancel_delayed_work(&old->grace))
			rvd_display_put(old);
		old->owned = true;
		hotplug = display_reattach(old, display, now);
		swap(old, display);
		io->reattached = 1;
	} else {
		if (user->displays >= rvd_user_displays && !capable(CAP_SYS_ADMIN)) {
			ret = -ENOSPC;
			goto err_unlock;
		}
		slot = slot_pick(rvd, display, io->slot,
				 io->create_flags & RVD_CREATE_EXACT_SLOT);
		if (IS_ERR(slot)) {
			ret = PTR_ERR(slot);
			goto err_unlock;
		}
		picked = slot;
		io->reattached = 0;
		display->slot = slot;
		display->id = ++rvd->next_id;
		display->generation = ++rvd->next_generation;
		/* The file takes over the first reference. */
		file = anon_inode_getfile("[rubylight-display]", &display_fops, display,
					  O_RDWR | O_CLOEXEC);
		if (IS_ERR(file)) {
			ret = PTR_ERR(file);
			goto err_unlock;
		}
		display->user = user;
		user->displays++;
		display->owned = true;
		display_plug(display, slot, now);
		apply_vblank_config(display);
	}
	slot = display->slot;
	io->display_id = display->id;
	io->generation = display->generation;
	io->assigned_slot = slot->index + 1;
	io->connector_id = slot->connector.base.id;
	io->crtc_id = slot->crtc.base.id;
	strscpy_pad(io->connector, slot->connector.name);
	mutex_unlock(&rvd->lock);

	if (left && left != slot)
		rvd_hotplug(left);
	if (hotplug)
		send_hotplug(display);
	rvd_display_put(old);

	/* Closing the file, if this fails, unplugs the display again. */
	ret = fds_add(fds, file);
	io->fd = ret;
	return min(ret, 0);

err_unlock:
	mutex_unlock(&rvd->lock);
	if (left)
		rvd_hotplug(left);
	/* The slot may have been cleared for this display. */
	if (picked && picked != left)
		rvd_hotplug(picked);
	rvd_display_put(display);
	return ret;
}

static int ioctl_list(void *context, void *arg, struct rvd_fds *fds)
{
	struct rvd_device *rvd = context;
	struct rvd_list_entry *entries;
	struct rvd_list *io = arg;
	u32 i, count = 0, copy;
	int ret = 0;

	if (memchr_inv(io->reserved, 0, sizeof(io->reserved)) ||
	    io->entry_size != sizeof(*entries))
		return -EINVAL;
	entries = kcalloc(RVD_SLOTS, sizeof(*entries), GFP_KERNEL);
	if (!entries)
		return -ENOMEM;

	mutex_lock(&rvd->lock);
	for (i = 0; i < RVD_SLOTS; i++) {
		struct rvd_slot *slot = &rvd->slots[i];
		struct rvd_display *display = slot->display;
		struct rvd_list_entry *entry = &entries[count];
		u64 now = ktime_get_ns();

		if (!display)
			continue;
		count++;
		entry->display_id = display->id;
		entry->slot = i + 1;
		entry->connector_id = slot->connector.base.id;
		entry->uid = from_kuid_munged(current_user_ns(), display->uid);
		if (display->owned) {
			entry->state |= RVD_LIST_OWNED;
		} else {
			entry->state |= RVD_LIST_IN_GRACE;
			if (display->grace_end_ns > now)
				entry->grace_left_ms = div_u64(display->grace_end_ns - now,
							       NSEC_PER_MSEC);
		}
		if (READ_ONCE(slot->scan.active) && !READ_ONCE(display->blocked))
			entry->state |= RVD_LIST_ACTIVE;
		strscpy_pad(entry->name, display->name);
		strscpy_pad(entry->connector, slot->connector.name);
		if (uid_eq(display->uid, current_euid()))
			memcpy(entry->identity, display->identity, RVD_IDENTITY_LEN);
	}
	mutex_unlock(&rvd->lock);

	copy = min(count, io->count);
	if (copy && copy_to_user(u64_to_user_ptr(io->entries_ptr), entries, copy * sizeof(*entries)))
		ret = -EFAULT;
	io->count = count;
	kfree(entries);
	return ret;
}

static const struct rvd_ioctl control_ioctls[] = {
	RVD_IOCTL(RVD_IOC_INFO, ioctl_info),
	RVD_IOCTL(RVD_IOC_CREATE, ioctl_create),
	RVD_IOCTL(RVD_IOC_LIST, ioctl_list),
};

static long control_ioctl(struct file *file, unsigned int cmd, unsigned long arg)
{
	return dispatch(control_ioctls, ARRAY_SIZE(control_ioctls), file->private_data, cmd, arg);
}

const struct file_operations rvd_control_fops = {
	.owner = THIS_MODULE,
	.unlocked_ioctl = control_ioctl,
	.compat_ioctl = compat_ptr_ioctl,
	.llseek = noop_llseek,
};

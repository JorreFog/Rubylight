// SPDX-License-Identifier: GPL-2.0-only
/*
 * The KMS side: connectors that report the plugged in displays, and atomic
 * commits that hand the compositor's framebuffers over.
 *
 * A commit that only flips is handed over in the compositor's own ioctl, before
 * its rendering finished and with that rendering's fence; the consumer does not
 * wait for a worker. The rest of a commit, up to the flip event at the vblank,
 * runs in a worker and never waits for a consumer, except as long as
 * hold_vblanks allows.
 */
#include <linux/math64.h>
#include <linux/rational.h>

#include <drm/drm_atomic_helper.h>
#include <drm/drm_atomic_state_helper.h>
#include <drm/drm_atomic_uapi.h>
#include <drm/drm_blend.h>
#include <drm/drm_color_mgmt.h>
#include <drm/drm_damage_helper.h>
#include <drm/drm_drv.h>
#include <drm/drm_edid.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_managed.h>
#include <drm/drm_mode_config.h>
#include <drm/drm_modes.h>
#include <drm/drm_modeset_helper_vtables.h>
#include <drm/drm_print.h>
#include <drm/drm_probe_helper.h>
#include <drm/drm_property.h>
#include <drm/drm_sysfs.h>
#include <drm/drm_vblank.h>

#include "rvd_drv.h"

#define COLOR_LUT_SIZE	RVD_LUT_SIZE
#define LEGACY_LUT_SIZE	256

/* Modes */

static u64 mode_mhz(const struct drm_display_mode *mode)
{
	return div_u64((u64)mode->clock * 1000000, mode->htotal * mode->vtotal);
}

static bool mode_ok(const struct drm_display_mode *mode)
{
	u64 mhz;

	if (mode->flags & (DRM_MODE_FLAG_INTERLACE | DRM_MODE_FLAG_DBLSCAN) || mode->vscan > 1)
		return false;
	if (mode->clock <= 0 || !mode->htotal || !mode->vtotal ||
	    mode->hdisplay < RVD_MIN_SIZE || mode->hdisplay > RVD_MAX_SIZE ||
	    mode->vdisplay < RVD_MIN_SIZE || mode->vdisplay > RVD_MAX_SIZE)
		return false;
	mhz = mode_mhz(mode);
	/* Room for the rounding of clocks to kHz */
	return mhz >= RVD_MIN_REFRESH_MHZ - 10 && mhz <= RVD_MAX_REFRESH_MHZ + 1000;
}

/*
 * Timings for a mode, with the short blanking of CVT-RB. DRM has clocks in kHz
 * and compositors compute the refresh from them, so take the blanking that
 * comes closest to the exact refresh. The vblank timer does not depend on it.
 */
int rvd_mode_timings(const struct rvd_mode *in, struct drm_display_mode *out)
{
	u64 best_error = U64_MAX, best_clock = 0;
	u32 htotal = in->width + 80, best = 0;
	u64 den = (u64)in->refresh_den * 1000;

	for (u32 blank = 14; blank < 14 + 64 && best_error; blank++) {
		u64 num, clock, back, error;

		if (check_mul_overflow((u64)htotal * (in->height + blank), (u64)in->refresh_num, &num))
			return -EINVAL;
		clock = div64_u64(num + den / 2, den);
		if (!clock || clock > INT_MAX)
			break;
		back = clock * den;
		error = back > num ? back - num : num - back;
		/* Relative to the size of num, which grows with the blanking */
		error = mul_u64_u64_div_u64(error, NSEC_PER_SEC * 1000, num);
		if (error < best_error) {
			best_error = error;
			best_clock = clock;
			best = blank;
		}
	}
	if (!best)
		return -EINVAL;

	memset(out, 0, sizeof(*out));
	out->type = DRM_MODE_TYPE_DRIVER;
	if (in->flags & RVD_MODE_PREFERRED)
		out->type |= DRM_MODE_TYPE_PREFERRED;
	out->clock = best_clock;
	out->hdisplay = in->width;
	out->hsync_start = in->width + 8;
	out->hsync_end = in->width + 40;
	out->htotal = htotal;
	out->vdisplay = in->height;
	out->vsync_start = in->height + best - 6 - 1 - 6;
	out->vsync_end = out->vsync_start + 6;
	out->vtotal = in->height + best;
	out->flags = DRM_MODE_FLAG_PHSYNC | DRM_MODE_FLAG_NVSYNC;
	drm_mode_set_name(out);
	return mode_ok(out) ? 0 : -EINVAL;
}

/* The exact refresh of a mode: the display's own, or what the clock says. */
static void mode_refresh(struct rvd_slot *slot, const struct drm_display_mode *mode,
			 u32 *num, u32 *den)
{
	struct rvd_display *display = rvd_slot_display(slot);
	unsigned long n, d;
	bool found = false;

	if (display) {
		mutex_lock(&display->config);
		for (u32 i = 0; i < display->mode_count && !found; i++) {
			const struct rvd_mode *own = &display->modes[i];
			struct drm_display_mode timings;

			if (own->width != mode->hdisplay || own->height != mode->vdisplay ||
			    rvd_mode_timings(own, &timings))
				continue;
			found = drm_mode_match(&timings, mode, DRM_MODE_MATCH_TIMINGS |
							       DRM_MODE_MATCH_CLOCK);
			*num = own->refresh_num;
			*den = own->refresh_den;
		}
		mutex_unlock(&display->config);
		rvd_display_put(display);
	}
	if (found)
		return;
	rational_best_approximation((unsigned long)mode->clock * 1000,
				    (unsigned long)mode->htotal * mode->vtotal,
				    U32_MAX, U32_MAX, &n, &d);
	*num = n;
	*den = d;
}

/* Connector */

static void hotplug_event(struct rvd_slot *slot)
{
	int idx;

	if (!drm_dev_enter(&slot->rvd->drm, &idx))
		return;
	drm_sysfs_connector_hotplug_event(&slot->connector);
	drm_dev_exit(idx);
}

/* A display was plugged in or out, or changed. Does not wait for the compositor. */
void rvd_hotplug(struct rvd_slot *slot)
{
	struct mutex *lock = &slot->rvd->drm.mode_config.mutex;
	struct drm_connector *connector = &slot->connector;

	/*
	 * Keep the status that sysfs and clients other than the compositor see
	 * up to date. While someone probes connectors, that does it.
	 */
	if (mutex_trylock(lock)) {
		connector->status = READ_ONCE(slot->display) && !READ_ONCE(slot->hide) ?
			connector_status_connected : connector_status_disconnected;
		connector->epoch_counter++;
		mutex_unlock(lock);
	}
	hotplug_event(slot);
}

static void replug_work(struct work_struct *work)
{
	hotplug_event(container_of(work, struct rvd_slot, replug));
}

static enum drm_connector_status connector_detect(struct drm_connector *connector, bool force)
{
	struct rvd_slot *slot = connector_to_slot(connector);
	enum drm_connector_status status = connector_status_disconnected;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	if (!slot->display) {
		slot->stale = false;
	} else if (slot->hide) {
		/* The compositor still has the last monitor. Now it has seen it go. */
		slot->hide = false;
		slot->stale = false;
		queue_work(system_highpri_wq, &slot->replug);
	} else {
		status = connector_status_connected;
		slot->probed = true;
		if (!slot->display->times.probe)
			slot->display->times.probe = ktime_get_ns();
	}
	spin_unlock_irqrestore(&slot->lock, flags);
	return status;
}

/* The range the vblank timer follows, for a VRR display whose EDID gives none */
static void default_vrr_range(struct drm_connector *connector, const struct rvd_display *display)
{
	struct drm_monitor_range_info *range = &connector->display_info.monitor_range;
	u32 high = 0;

	if (range->max_vfreq)
		return;
	for (u32 i = 0; i < display->mode_count; i++)
		high = max(high, DIV_ROUND_CLOSEST(display->modes[i].refresh_num,
						   display->modes[i].refresh_den));
	range->max_vfreq = high;
	range->min_vfreq = DIV_ROUND_UP(display->vrr_min_mhz, 1000) ?: DIV_ROUND_UP(high, 3);
}

static int connector_get_modes(struct drm_connector *connector)
{
	struct rvd_slot *slot = connector_to_slot(connector);
	struct rvd_display *display = rvd_slot_display(slot);
	int count = 0;
	u32 flags;

	if (!display)
		return 0;

	mutex_lock(&display->config);
	flags = READ_ONCE(display->flags);
	drm_edid_connector_update(connector, display->edid);
	if (display->width_mm && display->height_mm) {
		connector->display_info.width_mm = display->width_mm;
		connector->display_info.height_mm = display->height_mm;
	}
	connector->display_info.bpc = display->max_bpc ?: flags & RVD_DISPLAY_HDR ? 10 : 8;
	drm_connector_set_vrr_capable_property(connector, flags & RVD_DISPLAY_VRR);
	if (flags & RVD_DISPLAY_VRR)
		default_vrr_range(connector, display);

	for (u32 i = 0; i < display->mode_count; i++) {
		struct drm_display_mode timings, *mode;

		if (rvd_mode_timings(&display->modes[i], &timings))
			continue;
		mode = drm_mode_duplicate(connector->dev, &timings);
		if (!mode)
			break;
		drm_mode_probed_add(connector, mode);
		count++;
	}
	mutex_unlock(&display->config);
	rvd_display_put(display);
	return count;
}

static int connector_atomic_check(struct drm_connector *connector,
				  struct drm_atomic_commit *state)
{
	struct drm_connector_state *old = drm_atomic_get_old_connector_state(state, connector);
	struct drm_connector_state *new = drm_atomic_get_new_connector_state(state, connector);
	struct drm_crtc_state *crtc_state;
	struct rvd_display *display;
	bool hdr, changed;

	/* As with planes, what was set before stays valid. */
	changed = !drm_connector_atomic_hdr_metadata_equal(old, new) ||
		  old->colorspace != new->colorspace;
	if (!new->crtc || (!changed && old->max_bpc == new->max_bpc))
		return 0;

	display = rvd_slot_display(connector_to_slot(connector));
	hdr = !display || rvd_display_has(display, RVD_DISPLAY_HDR);
	rvd_display_put(display);
	if (!changed || hdr ||
	    (!new->hdr_output_metadata &&
	     new->colorspace == DRM_MODE_COLORIMETRY_DEFAULT)) {
		/* The same buffer looks different: hand it over again. */
		crtc_state = drm_atomic_get_crtc_state(state, new->crtc);
		if (IS_ERR(crtc_state))
			return PTR_ERR(crtc_state);
		return crtc_state->active ? drm_atomic_add_affected_planes(state, new->crtc) : 0;
	}
	drm_dbg_kms(connector->dev, "display without RVD_DISPLAY_HDR\n");
	return -EINVAL;
}

static const struct drm_connector_helper_funcs connector_helper_funcs = {
	.get_modes = connector_get_modes,
	.atomic_check = connector_atomic_check,
};

static const struct drm_connector_funcs connector_funcs = {
	.detect = connector_detect,
	.fill_modes = drm_helper_probe_single_connector_modes,
	.reset = drm_atomic_helper_connector_reset,
	.atomic_duplicate_state = drm_atomic_helper_connector_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_connector_destroy_state,
};

/* Planes */

static const u32 primary_formats[] = {
	DRM_FORMAT_XRGB8888,
	DRM_FORMAT_ARGB8888,
	DRM_FORMAT_XBGR8888,
	DRM_FORMAT_ABGR8888,
	DRM_FORMAT_XRGB2101010,
	DRM_FORMAT_ARGB2101010,
	DRM_FORMAT_XBGR2101010,
	DRM_FORMAT_ABGR2101010,
	DRM_FORMAT_XRGB16161616F,
	DRM_FORMAT_ARGB16161616F,
	DRM_FORMAT_XBGR16161616F,
	DRM_FORMAT_ABGR16161616F,
	DRM_FORMAT_XRGB16161616,
	DRM_FORMAT_ARGB16161616,
	DRM_FORMAT_XBGR16161616,
	DRM_FORMAT_ABGR16161616,
	DRM_FORMAT_RGB565,
};

static const u32 cursor_formats[] = {
	DRM_FORMAT_ARGB8888,
};

static const u64 cursor_modifiers[] = {
	DRM_FORMAT_MOD_LINEAR,
	DRM_FORMAT_MOD_INVALID,
};

#define MAX_MODIFIERS 256

static void add_modifier(u64 *list, u32 *count, u64 modifier)
{
	if (*count < MAX_MODIFIERS - 1)
		list[(*count)++] = modifier;
}

#define AMD_MOD(version, tile) \
	(AMD_FMT_MOD | AMD_FMT_MOD_SET(TILE_VERSION, AMD_FMT_MOD_TILE_VER_##version) | \
	 AMD_FMT_MOD_SET(TILE, AMD_FMT_MOD_TILE_##tile))

/*
 * What compositors may allocate in: they pick from the layouts their GPU and
 * the primary plane have in common. It is the consumer that reads the buffer,
 * normally on the same GPU, so list the uncompressed layouts GPUs scan out.
 * Terminated with DRM_FORMAT_MOD_INVALID; for the caller to free.
 */
static u64 *primary_modifiers(void)
{
	u64 *list = kcalloc(MAX_MODIFIERS, sizeof(*list), GFP_KERNEL);
	u32 count = 0;
	int i, j;

	if (!list)
		return NULL;
	if (rvd_linear_only)
		goto linear;

	add_modifier(list, &count, AMD_MOD(GFX12, GFX12_256K_2D));
	add_modifier(list, &count, AMD_MOD(GFX12, GFX12_64K_2D));
	for (i = 6; i >= 3; i--) {
		for (j = 5; j >= 0; j--) {
			u64 bits = AMD_FMT_MOD_SET(PIPE_XOR_BITS, i) | AMD_FMT_MOD_SET(PACKERS, j);

			add_modifier(list, &count, AMD_MOD(GFX11, GFX11_256K_R_X) | bits);
			add_modifier(list, &count, AMD_MOD(GFX11, GFX9_64K_R_X) | bits);
			add_modifier(list, &count, AMD_MOD(GFX10_RBPLUS, GFX9_64K_R_X) | bits);
		}
	}
	for (i = 6; i >= 0; i--)
		add_modifier(list, &count,
			     AMD_MOD(GFX10, GFX9_64K_R_X) | AMD_FMT_MOD_SET(PIPE_XOR_BITS, i));
	for (i = 6; i >= 0; i--) {
		for (j = 4; j >= 0; j--) {
			u64 bits = AMD_FMT_MOD_SET(PIPE_XOR_BITS, i) |
				   AMD_FMT_MOD_SET(BANK_XOR_BITS, j);

			add_modifier(list, &count, AMD_MOD(GFX9, GFX9_64K_D_X) | bits);
			add_modifier(list, &count, AMD_MOD(GFX9, GFX9_64K_S_X) | bits);
		}
	}
	add_modifier(list, &count, AMD_MOD(GFX9, GFX9_64K_D));
	add_modifier(list, &count, AMD_MOD(GFX9, GFX9_64K_S));

	/* NVIDIA's generic page kind: Turing and later, then Fermi to Volta */
	for (i = 5; i >= 0; i--)
		add_modifier(list, &count, DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D(0, 1, 2, 0x06, i));
	for (i = 5; i >= 0; i--)
		add_modifier(list, &count, DRM_FORMAT_MOD_NVIDIA_BLOCK_LINEAR_2D(0, 1, 0, 0xfe, i));

	add_modifier(list, &count, I915_FORMAT_MOD_4_TILED);
	add_modifier(list, &count, I915_FORMAT_MOD_Y_TILED);
	add_modifier(list, &count, I915_FORMAT_MOD_X_TILED);
linear:
	add_modifier(list, &count, DRM_FORMAT_MOD_LINEAR);
	list[count] = DRM_FORMAT_MOD_INVALID;
	return list;
}

static bool primary_format_mod_supported(struct drm_plane *plane, u32 format, u64 modifier)
{
	return rvd_linear_only ? modifier == DRM_FORMAT_MOD_LINEAR : rvd_modifier_known(modifier);
}

static bool cursor_format_mod_supported(struct drm_plane *plane, u32 format, u64 modifier)
{
	return modifier == DRM_FORMAT_MOD_LINEAR;
}

static struct rvd_slot *plane_to_slot(struct drm_plane *plane)
{
	/* A plane works with one CRTC, and both are in slot order. */
	return &to_rvd(plane->dev)->slots[__ffs(plane->possible_crtcs)];
}

/*
 * A display's flags limit what is newly set. What was set before stays valid, or
 * a commit that only drags the plane along, even one that turns the output off,
 * would fail.
 */
static bool plane_changes(const struct drm_atomic_commit *state, struct drm_plane *plane,
			  const struct drm_crtc_state *crtc_state)
{
	const struct drm_plane_state *old = drm_atomic_get_old_plane_state(state, plane);
	const struct drm_plane_state *new = drm_atomic_get_new_plane_state(state, plane);

	return crtc_state->enable &&
	       (old->fb != new->fb || old->crtc != new->crtc || old->rotation != new->rotation ||
		old->crtc_x != new->crtc_x || old->crtc_y != new->crtc_y ||
		old->crtc_w != new->crtc_w || old->crtc_h != new->crtc_h ||
		old->src_x != new->src_x || old->src_y != new->src_y ||
		old->src_w != new->src_w || old->src_h != new->src_h);
}

static int primary_check_untransformed(const struct drm_plane_state *state)
{
	const struct drm_framebuffer *fb = state->fb;
	const struct drm_rect *src = &state->src;

	if (state->rotation != DRM_MODE_ROTATE_0)
		return -EINVAL;
	if ((src->x1 | src->y1 | src->x2 | src->y2) & 0xffff)
		return -EINVAL;
	/* A crop is an offset, which only linear buffers have. */
	if (fb->modifier != DRM_FORMAT_MOD_LINEAR &&
	    (src->x1 || src->y1 || src->x2 >> 16 != fb->width || src->y2 >> 16 != fb->height))
		return -EINVAL;
	return 0;
}

static int primary_atomic_check(struct drm_plane *plane, struct drm_atomic_commit *state)
{
	struct drm_plane_state *new = drm_atomic_get_new_plane_state(state, plane);
	struct rvd_display *display;
	struct drm_crtc_state *crtc_state;
	bool transform;
	int ret;

	if (!new->crtc)
		return 0;
	crtc_state = drm_atomic_get_new_crtc_state(state, new->crtc);
	if (WARN_ON(!crtc_state))
		return -EINVAL;

	display = rvd_slot_display(plane_to_slot(plane));
	transform = !display || rvd_display_has(display, RVD_DISPLAY_TRANSFORM) ||
		    !plane_changes(state, plane, crtc_state);
	rvd_display_put(display);

	ret = drm_atomic_helper_check_plane_state(new, crtc_state,
						  transform ? DRM_PLANE_NO_SCALING / 64 :
							      DRM_PLANE_NO_SCALING,
						  transform ? DRM_PLANE_NO_SCALING * 64 :
							      DRM_PLANE_NO_SCALING,
						  transform, true);
	if (ret)
		return ret;
	if (new->visible && !transform) {
		ret = primary_check_untransformed(new);
		if (ret)
			drm_dbg_kms(plane->dev, "display without RVD_DISPLAY_TRANSFORM\n");
	}
	return ret;
}

static int cursor_atomic_check(struct drm_plane *plane, struct drm_atomic_commit *state)
{
	struct drm_plane_state *new = drm_atomic_get_new_plane_state(state, plane);
	struct rvd_display *display;
	struct drm_crtc_state *crtc_state;
	bool wanted;
	int ret;

	if (!new->crtc)
		return 0;
	crtc_state = drm_atomic_get_new_crtc_state(state, new->crtc);
	if (WARN_ON(!crtc_state))
		return -EINVAL;

	display = rvd_slot_display(plane_to_slot(plane));
	wanted = !display || rvd_display_has(display, RVD_DISPLAY_CURSOR) ||
		 !plane_changes(state, plane, crtc_state);
	rvd_display_put(display);
	if (!wanted) {
		drm_dbg_kms(plane->dev, "display without RVD_DISPLAY_CURSOR\n");
		return -EINVAL;
	}
	ret = drm_atomic_helper_check_plane_state(new, crtc_state, DRM_PLANE_NO_SCALING,
						  DRM_PLANE_NO_SCALING, true, true);
	if (ret)
		return ret;
	if (new->fb && ((new->src_w >> 16) > RVD_MAX_CURSOR || (new->src_h >> 16) > RVD_MAX_CURSOR ||
			!new->src_w || !new->src_h ||
			(new->src_x | new->src_y | new->src_w | new->src_h) & 0xffff))
		return -EINVAL;
	return 0;
}

/* Planes have no hardware; atomic_commit() hands over what they show. */
static void plane_atomic_update(struct drm_plane *plane, struct drm_atomic_commit *state)
{
}

static const struct drm_plane_helper_funcs primary_helper_funcs = {
	.atomic_check = primary_atomic_check,
	.atomic_update = plane_atomic_update,
};

static const struct drm_plane_helper_funcs cursor_helper_funcs = {
	.atomic_check = cursor_atomic_check,
	.atomic_update = plane_atomic_update,
};

static const struct drm_plane_funcs primary_funcs = {
	.update_plane = drm_atomic_helper_update_plane,
	.disable_plane = drm_atomic_helper_disable_plane,
	.reset = drm_atomic_helper_plane_reset,
	.atomic_duplicate_state = drm_atomic_helper_plane_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_plane_destroy_state,
	.format_mod_supported = primary_format_mod_supported,
};

static const struct drm_plane_funcs cursor_funcs = {
	.update_plane = drm_atomic_helper_update_plane,
	.disable_plane = drm_atomic_helper_disable_plane,
	.reset = drm_atomic_helper_plane_reset,
	.atomic_duplicate_state = drm_atomic_helper_plane_duplicate_state,
	.atomic_destroy_state = drm_atomic_helper_plane_destroy_state,
	.format_mod_supported = cursor_format_mod_supported,
};

/* CRTC state */

static void crtc_state_drop(struct rvd_crtc_state *state)
{
	if (state->cursor_obj) {
		drm_gem_vunmap(state->cursor_obj, &state->cursor_map);
		drm_gem_object_put(state->cursor_obj);
		state->cursor_obj = NULL;
	}
	rvd_frame_put(state->frame);
	state->frame = NULL;
	rvd_image_put(state->image);
	state->image = NULL;
}

static struct drm_crtc_state *crtc_duplicate_state(struct drm_crtc *crtc)
{
	struct rvd_crtc_state *old = to_rvd_crtc_state(crtc->state), *new;

	if (WARN_ON(!crtc->state))
		return NULL;
	new = kzalloc(sizeof(*new), GFP_KERNEL);
	if (!new)
		return NULL;
	__drm_atomic_helper_crtc_duplicate_state(crtc, &new->base);
	new->refresh_num = old->refresh_num;
	new->refresh_den = old->refresh_den;
	return &new->base;
}

static void crtc_destroy_state(struct drm_crtc *crtc, struct drm_crtc_state *state)
{
	crtc_state_drop(to_rvd_crtc_state(state));
	__drm_atomic_helper_crtc_destroy_state(state);
	kfree(to_rvd_crtc_state(state));
}

static void crtc_reset(struct drm_crtc *crtc)
{
	struct rvd_crtc_state *state = kzalloc(sizeof(*state), GFP_KERNEL);

	if (crtc->state)
		crtc_destroy_state(crtc, crtc->state);
	__drm_atomic_helper_crtc_reset(crtc, state ? &state->base : NULL);
}

static enum drm_mode_status crtc_mode_valid(struct drm_crtc *crtc,
					    const struct drm_display_mode *mode)
{
	return mode_ok(mode) ? MODE_OK : MODE_BAD;
}

static int lut_size(const struct drm_property_blob *lut)
{
	return lut ? drm_color_lut_size(lut) : 0;
}

static int crtc_atomic_check(struct drm_crtc *crtc, struct drm_atomic_commit *state)
{
	struct drm_crtc_state *new = drm_atomic_get_new_crtc_state(state, crtc);
	struct rvd_display *display;
	bool color;
	int ret;

	if (new->active && new->color_mgmt_changed) {
		/* The same buffer looks different: hand it over again. */
		ret = drm_atomic_add_affected_planes(state, crtc);
		if (ret)
			return ret;
	}
	if (new->enable && new->color_mgmt_changed &&
	    (new->degamma_lut || new->ctm || new->gamma_lut)) {
		display = rvd_slot_display(crtc_to_slot(crtc));
		color = !display || rvd_display_has(display, RVD_DISPLAY_COLOR);
		rvd_display_put(display);
		if (!color) {
			drm_dbg_kms(crtc->dev, "display without RVD_DISPLAY_COLOR\n");
			return -EINVAL;
		}
		if (lut_size(new->degamma_lut) > COLOR_LUT_SIZE ||
		    lut_size(new->gamma_lut) > COLOR_LUT_SIZE)
			return -EINVAL;
	}
	return new->active ? drm_atomic_helper_check_crtc_primary_plane(new) : 0;
}

/* Flips */

static void vblank_config(struct rvd_slot *slot, const struct drm_crtc_state *state)
{
	struct rvd_display *display = rvd_slot_display(slot);
	bool standby = false, vrr = state->vrr_enabled;
	u32 vrr_min_mhz = 0;

	if (display) {
		vrr &= rvd_display_has(display, RVD_DISPLAY_VRR);
		vrr_min_mhz = READ_ONCE(display->vrr_min_mhz);
		standby = rvd_display_has(display, RVD_DISPLAY_STANDBY);
	}
	rvd_vblank_config(slot, vrr, vrr_min_mhz, standby);
	rvd_display_put(display);
}

static void crtc_atomic_enable(struct drm_crtc *crtc, struct drm_atomic_commit *state)
{
	struct drm_crtc_state *new = drm_atomic_get_new_crtc_state(state, crtc);
	struct rvd_slot *slot = crtc_to_slot(crtc);

	rvd_vblank_start(slot, to_rvd_crtc_state(new)->refresh_num,
			 to_rvd_crtc_state(new)->refresh_den);
	vblank_config(slot, new);
	drm_crtc_vblank_on(crtc);
}

static void crtc_atomic_disable(struct drm_crtc *crtc, struct drm_atomic_commit *state)
{
	drm_crtc_vblank_off(crtc);
	rvd_vblank_stop(crtc_to_slot(crtc));
}

/* The commit is complete at the next vblank. */
static void crtc_atomic_flush(struct drm_crtc *crtc, struct drm_atomic_commit *state)
{
	struct drm_crtc_state *new = drm_atomic_get_new_crtc_state(state, crtc);
	struct drm_crtc_state *old = drm_atomic_get_old_crtc_state(state, crtc);
	struct rvd_slot *slot = crtc_to_slot(crtc);
	struct drm_plane_state *old_primary;
	struct rvd_display *display;
	u32 hold = 0;

	if (new->active && !drm_atomic_crtc_needs_modeset(new) &&
	    new->vrr_enabled != old->vrr_enabled)
		vblank_config(slot, new);
	if (!new->event)
		return;

	display = rvd_slot_display(slot);
	if (display)
		hold = READ_ONCE(display->hold_vblanks);
	rvd_display_put(display);
	old_primary = drm_atomic_get_old_plane_state(state, slot->primary);

	spin_lock_irq(&crtc->dev->event_lock);
	if (new->active && !drm_crtc_vblank_get(crtc)) {
		WARN_ON(slot->flip.event);
		slot->flip.event = new->event;
		slot->flip.hold = hold;
		slot->flip.old_fb = old_primary && old_primary->fb &&
				    old_primary->fb != slot->primary->state->fb ?
				    to_rvd_fb(old_primary->fb) : NULL;
		slot->flip.armed = READ_ONCE(slot->vblank.count);
	} else {
		drm_crtc_send_vblank_event(crtc, new->event);
		if (old_primary && old_primary->fb)
			atomic64_inc(&to_rvd_fb(old_primary->fb)->returned);
	}
	new->event = NULL;
	spin_unlock_irq(&crtc->dev->event_lock);
	rvd_vblank_flip_pending(slot);
}

/* From the vblank timer. Returns whether a flip completed. */
bool rvd_flip_vblank(struct rvd_slot *slot, u32 count)
{
	struct rvd_flip *flip = &slot->flip;
	struct drm_crtc *crtc = &slot->crtc;
	bool done = false, held = false;
	unsigned long flags;

	spin_lock_irqsave(&crtc->dev->event_lock, flags);
	if (flip->event && flip->armed != count) {
		held = flip->hold && flip->old_fb && atomic_read(&flip->old_fb->holders);
		if (held) {
			flip->hold--;
		} else {
			if (flip->old_fb)
				atomic64_inc(&flip->old_fb->returned);
			drm_crtc_send_vblank_event(crtc, flip->event);
			flip->event = NULL;
			flip->old_fb = NULL;
			drm_crtc_vblank_put(crtc);
			done = true;
		}
	}
	spin_unlock_irqrestore(&crtc->dev->event_lock, flags);

	if (held) {
		spin_lock_irqsave(&slot->lock, flags);
		if (slot->display)
			slot->display->stats.held_vblanks++;
		spin_unlock_irqrestore(&slot->lock, flags);
		rvd_vblank_flip_pending(slot);
	}
	return done;
}

static const struct drm_crtc_helper_funcs crtc_helper_funcs = {
	.mode_valid = crtc_mode_valid,
	.atomic_check = crtc_atomic_check,
	.atomic_enable = crtc_atomic_enable,
	.atomic_disable = crtc_atomic_disable,
	.atomic_flush = crtc_atomic_flush,
};

static const struct drm_crtc_funcs crtc_funcs = {
	.set_config = drm_atomic_helper_set_config,
	.page_flip = drm_atomic_helper_page_flip,
	.reset = crtc_reset,
	.atomic_duplicate_state = crtc_duplicate_state,
	.atomic_destroy_state = crtc_destroy_state,
	.enable_vblank = rvd_enable_vblank,
	.disable_vblank = rvd_disable_vblank,
	.get_vblank_counter = rvd_get_vblank_counter,
	.get_vblank_timestamp = rvd_get_vblank_timestamp,
#ifdef CONFIG_DEBUG_FS
	.set_crc_source = rvd_set_crc_source,
	.verify_crc_source = rvd_verify_crc_source,
	.get_crc_sources = rvd_get_crc_sources,
#endif
};

/* Commits */

static void read_hdr(const struct drm_property_blob *blob, struct rvd_hdr_metadata *out)
{
	const struct hdr_output_metadata *in;

	memset(out, 0, sizeof(*out));
	if (!blob || blob->length < sizeof(*in))
		return;
	in = blob->data;
	if (in->metadata_type != HDMI_STATIC_METADATA_TYPE1)
		return;
	out->valid = 1;
	out->eotf = in->hdmi_metadata_type1.eotf;
	out->metadata_type = in->hdmi_metadata_type1.metadata_type;
	for (int i = 0; i < 3; i++) {
		out->primaries[i][0] = in->hdmi_metadata_type1.display_primaries[i].x;
		out->primaries[i][1] = in->hdmi_metadata_type1.display_primaries[i].y;
	}
	out->white_point[0] = in->hdmi_metadata_type1.white_point.x;
	out->white_point[1] = in->hdmi_metadata_type1.white_point.y;
	out->max_mastering_luminance = in->hdmi_metadata_type1.max_display_mastering_luminance;
	out->min_mastering_luminance = in->hdmi_metadata_type1.min_display_mastering_luminance;
	out->max_cll = in->hdmi_metadata_type1.max_cll;
	out->max_fall = in->hdmi_metadata_type1.max_fall;
}

static struct rvd_image *image_alloc(u32 width, u32 height)
{
	struct rvd_image *image = kvzalloc(struct_size(image, data, width * height * 4), GFP_KERNEL);

	if (!image)
		return NULL;
	kref_init(&image->ref);
	image->width = width;
	image->height = height;
	return image;
}

static bool cursor_image_changed(const struct drm_plane_state *old,
				 const struct drm_plane_state *new)
{
	return new->fb && (new->fb != old->fb || new->src_x != old->src_x ||
			   new->src_y != old->src_y || new->src_w != old->src_w ||
			   new->src_h != old->src_h || drm_plane_get_damage_clips_count(new));
}

/* Everything of a commit's handover that can fail */
static int prepare_handover(struct drm_atomic_commit *state)
{
	struct drm_crtc_state *new;
	struct drm_crtc *crtc;
	int i, ret;

	for_each_new_crtc_in_state(state, crtc, new, i) {
		struct rvd_crtc_state *own = to_rvd_crtc_state(new);
		struct rvd_slot *slot = crtc_to_slot(crtc);
		struct drm_plane_state *cursor, *old_cursor;

		if (!new->active)
			continue;
		if (drm_atomic_crtc_needs_modeset(new) || !own->refresh_num)
			mode_refresh(slot, &new->adjusted_mode, &own->refresh_num,
				     &own->refresh_den);
		own->frame = rvd_frame_alloc();
		if (!own->frame)
			return -ENOMEM;

		cursor = drm_atomic_get_new_plane_state(state, slot->cursor);
		old_cursor = drm_atomic_get_old_plane_state(state, slot->cursor);
		if (!cursor || !cursor_image_changed(old_cursor, cursor))
			continue;
		own->image = image_alloc(cursor->src_w >> 16, cursor->src_h >> 16);
		if (!own->image)
			return -ENOMEM;
		ret = drm_gem_vmap(cursor->fb->obj[0], &own->cursor_map);
		if (ret)
			return ret;
		own->cursor_obj = cursor->fb->obj[0];
		drm_gem_object_get(own->cursor_obj);
	}
	return 0;
}

static void copy_cursor(struct rvd_crtc_state *own, const struct drm_plane_state *cursor)
{
	const struct drm_framebuffer *fb = cursor->fb;
	struct rvd_image *image = own->image;
	size_t row = image->width * 4;

	bool ok = !rvd_gem_begin_read(own->cursor_obj);

	for (u32 y = 0; y < image->height; y++)
		iosys_map_memcpy_from(image->data + y * row, &own->cursor_map,
				      fb->offsets[0] + ((cursor->src_y >> 16) + y) * fb->pitches[0] +
				      (cursor->src_x >> 16) * 4, row);
	if (ok)
		rvd_gem_end_read(own->cursor_obj);
	drm_gem_vunmap(own->cursor_obj, &own->cursor_map);
	drm_gem_object_put(own->cursor_obj);
	own->cursor_obj = NULL;
}

/* Under slot->lock: the compositor's commits are for the current display again. */
static struct rvd_display *current_display(struct rvd_slot *slot)
{
	struct rvd_display *display = slot->display;

	if (display && display->blocked && slot->probed)
		display->blocked = false;
	return display && !display->blocked ? display : NULL;
}

static void handover_cursor(struct rvd_slot *slot, struct drm_atomic_commit *state,
			    struct rvd_crtc_state *own)
{
	struct drm_plane_state *cursor = drm_atomic_get_new_plane_state(state, slot->cursor);
	struct rvd_scanout *scan = &slot->scan;
	struct rvd_display *display;
	struct rvd_image *drop = NULL;
	unsigned long flags;
	bool visible;

	if (!cursor)
		return;
	if (own->image)
		copy_cursor(own, cursor);

	visible = cursor->fb && cursor->crtc;
	spin_lock_irqsave(&slot->lock, flags);
	display = current_display(slot);
	if (own->image) {
		const struct rvd_image *old = scan->image;

		drop = own->image;
		/* Compositors redraw the same cursor into the next buffer. */
		if (!old || old->width != drop->width || old->height != drop->height ||
		    memcmp(old->data, drop->data, drop->width * drop->height * 4)) {
			drop->serial = ++scan->cursor_serial;
			swap(scan->image, drop);
			if (display)
				display->stats.cursor_images++;
		}
		own->image = NULL;
	} else if (scan->cursor_visible == visible &&
		   (!visible || (scan->cursor_x == cursor->crtc_x &&
				 scan->cursor_y == cursor->crtc_y &&
				 scan->hot_x == cursor->hotspot_x &&
				 scan->hot_y == cursor->hotspot_y))) {
		spin_unlock_irqrestore(&slot->lock, flags);
		return;
	}
	scan->cursor_visible = visible;
	if (visible) {
		scan->cursor_x = cursor->crtc_x;
		scan->cursor_y = cursor->crtc_y;
		scan->hot_x = cursor->hotspot_x;
		scan->hot_y = cursor->hotspot_y;
		scan->hotspot_valid = rvd_cursor_hotspot;
	}
	scan->cursor_ns = ktime_get_ns();
	scan->cursor_serial++;
	if (display) {
		display->stats.cursor_updates++;
		wake_up_interruptible_poll(&display->wait, EPOLLPRI);
	}
	spin_unlock_irqrestore(&slot->lock, flags);
	rvd_image_put(drop);
}

/*
 * Update what is known of the output. Returns whether the picture looks
 * different although the primary plane is the same.
 */
static bool handover_output(struct rvd_slot *slot, struct drm_atomic_commit *state,
			    struct drm_crtc_state *new, bool modeset)
{
	struct drm_connector_state *conn = drm_atomic_get_new_connector_state(state,
									      &slot->connector);
	struct rvd_crtc_state *own = to_rvd_crtc_state(new);
	struct drm_property_blob *drop[3] = {};
	struct rvd_scanout *scan = &slot->scan;
	bool changed = modeset, state_changed = modeset;
	struct rvd_hdr_metadata hdr;
	struct rvd_display *display;
	struct rvd_frame *old_frame = NULL;
	unsigned long flags;

	if (conn)
		read_hdr(conn->hdr_output_metadata, &hdr);

	spin_lock_irqsave(&slot->lock, flags);
	display = current_display(slot);
	if (display)
		display->stats.commits++;
	if (modeset) {
		scan->active = new->active;
		scan->mode_width = new->active ? new->mode.hdisplay : 0;
		scan->mode_height = new->active ? new->mode.vdisplay : 0;
		scan->refresh_num = own->refresh_num;
		scan->refresh_den = own->refresh_den;
		if (display && new->active) {
			display->stats.modesets++;
			if (!display->times.modeset)
				display->times.modeset = ktime_get_ns();
		}
		if (!new->active) {
			old_frame = scan->frame;
			scan->frame = NULL;
			/* The last owner's picture is off the screen. */
			if (slot->display)
				slot->display->blocked = false;
		}
	}
	if (scan->vrr != new->vrr_enabled) {
		scan->vrr = new->vrr_enabled;
		state_changed = true;
	}
	if (conn && (memcmp(&hdr, &scan->hdr, sizeof(hdr)) || scan->colorspace != conn->colorspace ||
		     scan->max_bpc != conn->max_bpc)) {
		scan->hdr = hdr;
		scan->colorspace = conn->colorspace;
		scan->max_bpc = conn->max_bpc;
		changed = true;
	}
	if (scan->degamma != new->degamma_lut || scan->ctm != new->ctm ||
	    scan->gamma != new->gamma_lut) {
		drop[0] = scan->degamma;
		drop[1] = scan->ctm;
		drop[2] = scan->gamma;
		scan->degamma = new->degamma_lut ? drm_property_blob_get(new->degamma_lut) : NULL;
		scan->ctm = new->ctm ? drm_property_blob_get(new->ctm) : NULL;
		scan->gamma = new->gamma_lut ? drm_property_blob_get(new->gamma_lut) : NULL;
		scan->color_serial++;
		changed = true;
	}
	if (changed || state_changed) {
		scan->state_serial++;
		if (display)
			wake_up_interruptible_poll(&display->wait, EPOLLPRI);
	}
	spin_unlock_irqrestore(&slot->lock, flags);

	for (int i = 0; i < ARRAY_SIZE(drop); i++)
		drm_property_blob_put(drop[i]);
	rvd_frame_put(old_frame);
	return changed;
}

static void read_damage(const struct drm_plane_state *old, const struct drm_plane_state *new,
			struct rvd_damage *damage)
{
	struct drm_atomic_helper_damage_iter iter;
	struct rvd_damage one = { .count = 1 };
	struct drm_rect rect;

	drm_atomic_helper_damage_iter_init(&iter, old, new);
	drm_atomic_for_each_plane_damage(&iter, &rect) {
		one.rects[0].x1 = rect.x1;
		one.rects[0].y1 = rect.y1;
		one.rects[0].x2 = rect.x2;
		one.rects[0].y2 = rect.y2;
		rvd_damage_add(damage, &one);
	}
}

/* Tell the consumer what a commit shows. The state was swapped in already. */
static void handover(struct rvd_slot *slot, struct drm_atomic_commit *state,
		     struct drm_crtc_state *new, u64 now)
{
	struct drm_plane_state *plane = drm_atomic_get_new_plane_state(state, slot->primary);
	struct drm_plane_state *old = drm_atomic_get_old_plane_state(state, slot->primary);
	bool modeset = drm_atomic_crtc_needs_modeset(new);
	struct rvd_crtc_state *own = to_rvd_crtc_state(new);
	struct rvd_scanout *scan = &slot->scan;
	struct rvd_damage damage = {};
	struct rvd_frame *frame;
	unsigned long flags;
	bool changed;

	own->handed_over = true;
	changed = handover_output(slot, state, new, modeset);
	if (!new->active)
		return;
	handover_cursor(slot, state, own);

	if (!plane || !plane->visible || WARN_ON(!plane->fb))
		return;
	if (changed || !drm_rect_equals(&plane->dst, &old->dst) || plane->rotation != old->rotation)
		damage.full = true;
	else if (plane->fb == old->fb && !drm_plane_get_damage_clips_count(plane) &&
		 drm_rect_equals(&plane->src, &old->src)) {
		/* A cursor move or another property: the same picture */
		spin_lock_irqsave(&slot->lock, flags);
		if (slot->display)
			slot->display->stats.unchanged++;
		spin_unlock_irqrestore(&slot->lock, flags);
		return;
	} else {
		read_damage(old, plane, &damage);
	}

	/* Drawing into the buffer on the screen: whoever holds it reads two pictures. */
	if (plane->fb == old->fb)
		atomic64_inc(&to_rvd_fb(plane->fb)->returned);

	frame = own->frame;
	own->frame = NULL;
	drm_framebuffer_get(plane->fb);
	frame->fb = plane->fb;
	if (plane->fence && !dma_fence_is_signaled(plane->fence))
		frame->fence = dma_fence_get(plane->fence);
	frame->returned = atomic64_read(&to_rvd_fb(plane->fb)->returned);
	frame->commit_ns = now;
	frame->vblank_ns = rvd_vblank_next(slot);
	frame->src = plane->src;
	frame->dst = plane->dst;
	frame->rotation = plane->rotation;
	frame->mode_width = new->mode.hdisplay;
	frame->mode_height = new->mode.vdisplay;
	frame->refresh_mhz = DIV_ROUND_CLOSEST_ULL((u64)own->refresh_num * 1000, own->refresh_den);
	spin_lock_irqsave(&slot->lock, flags);
	/* A display without HDR ignores what a compositor may have left behind. */
	if (!slot->display || rvd_display_has(slot->display, RVD_DISPLAY_HDR)) {
		frame->colorspace = scan->colorspace;
		frame->hdr = scan->hdr;
	}
	frame->max_bpc = scan->max_bpc;
	frame->color_serial = scan->color_serial;
	spin_unlock_irqrestore(&slot->lock, flags);

	rvd_slot_publish(slot, frame, &damage, modeset);
	rvd_frame_put(frame);
}

/*
 * Whether a commit can be handed over before its rendering is done: no mode
 * set, nothing on its way before it, and no cursor image still being drawn.
 */
static bool handover_early(struct rvd_slot *slot, struct drm_atomic_commit *state,
			   struct drm_crtc_state *old, struct drm_crtc_state *new)
{
	struct drm_plane_state *cursor = drm_atomic_get_new_plane_state(state, slot->cursor);

	if (!new->active || drm_atomic_crtc_needs_modeset(new))
		return false;
	if (old->commit && (!completion_done(&old->commit->hw_done) ||
			    !completion_done(&old->commit->flip_done)))
		return false;
	return !cursor || !to_rvd_crtc_state(new)->image || !cursor->fence ||
	       dma_fence_is_signaled(cursor->fence);
}

/* If a flip never completed, its vblank must not find a freed framebuffer. */
static void forget_old_fbs(struct drm_atomic_commit *state)
{
	struct drm_plane_state *old;
	struct drm_plane *plane;
	int i;

	spin_lock_irq(&state->dev->event_lock);
	for_each_old_plane_in_state(state, plane, old, i) {
		struct rvd_flip *flip = &plane_to_slot(plane)->flip;

		if (old->fb && flip->old_fb == to_rvd_fb(old->fb))
			flip->old_fb = NULL;
	}
	spin_unlock_irq(&state->dev->event_lock);
}

static void commit_tail(struct drm_atomic_commit *state)
{
	struct drm_device *dev = state->dev;
	struct drm_crtc_state *new;
	struct drm_crtc *crtc;
	u64 now = ktime_get_ns();
	int i;

	drm_atomic_helper_wait_for_fences(dev, state, false);
	drm_atomic_helper_wait_for_dependencies(state);

	drm_atomic_helper_commit_modeset_disables(dev, state);
	drm_atomic_helper_commit_modeset_enables(dev, state);
	for_each_new_crtc_in_state(state, crtc, new, i)
		if (!to_rvd_crtc_state(new)->handed_over)
			handover(crtc_to_slot(crtc), state, new, now);
	/* Arms the flips. */
	drm_atomic_helper_commit_planes(dev, state, 0);

	drm_atomic_helper_commit_hw_done(state);
	drm_atomic_helper_wait_for_flip_done(dev, state);
	forget_old_fbs(state);
	drm_atomic_helper_cleanup_planes(dev, state);
	drm_atomic_helper_commit_cleanup_done(state);
	drm_atomic_commit_put(state);
}

static void commit_work(struct work_struct *work)
{
	commit_tail(container_of(work, struct drm_atomic_commit, commit_work));
}

static int atomic_commit(struct drm_device *dev, struct drm_atomic_commit *state, bool nonblock)
{
	struct drm_crtc_state *old, *new;
	u64 now = ktime_get_ns();
	struct drm_crtc *crtc;
	int i, ret;

	ret = drm_atomic_helper_setup_commit(state, nonblock);
	if (ret)
		return ret;
	ret = drm_atomic_helper_prepare_planes(dev, state);
	if (ret)
		return ret;
	ret = prepare_handover(state);
	if (ret)
		goto err_planes;
	INIT_WORK(&state->commit_work, commit_work);
	ret = drm_atomic_helper_swap_state(state, true);
	if (ret)
		goto err_planes;

	/* The commit happens. */
	for_each_oldnew_crtc_in_state(state, crtc, old, new, i)
		if (handover_early(crtc_to_slot(crtc), state, old, new))
			handover(crtc_to_slot(crtc), state, new, now);

	drm_atomic_commit_get(state);
	if (nonblock)
		queue_work(to_rvd(dev)->commits, &state->commit_work);
	else
		commit_tail(state);
	return 0;

err_planes:
	drm_atomic_helper_unprepare_planes(dev, state);
	return ret;
}

static const struct drm_mode_config_funcs mode_config_funcs = {
	.fb_create = rvd_fb_create,
	.atomic_check = drm_atomic_helper_check,
	.atomic_commit = atomic_commit,
};

/* Setup */

static struct drm_plane *plane_init(struct rvd_device *rvd, u32 index, enum drm_plane_type type,
				    const u64 *modifiers)
{
	bool primary = type == DRM_PLANE_TYPE_PRIMARY;
	struct rvd_plane *plane;
	int ret;

	plane = drmm_universal_plane_alloc(&rvd->drm, struct rvd_plane, base, BIT(index),
					   primary ? &primary_funcs : &cursor_funcs,
					   primary ? primary_formats : cursor_formats,
					   primary ? ARRAY_SIZE(primary_formats) :
						     ARRAY_SIZE(cursor_formats),
					   modifiers, type, NULL);
	if (IS_ERR(plane))
		return ERR_CAST(plane);
	drm_plane_helper_add(&plane->base, primary ? &primary_helper_funcs : &cursor_helper_funcs);
	/* For the primary plane, on black, the same as ignoring alpha */
	ret = drm_plane_create_blend_mode_property(&plane->base, BIT(DRM_MODE_BLEND_PREMULTI));
	return ret ? ERR_PTR(ret) : &plane->base;
}

static int slot_init(struct rvd_device *rvd, u32 index, const u64 *modifiers)
{
	struct rvd_slot *slot = &rvd->slots[index];
	struct drm_connector *connector = &slot->connector;
	struct drm_device *drm = &rvd->drm;
	int ret;

	slot->rvd = rvd;
	slot->index = index;
	spin_lock_init(&slot->lock);
	INIT_WORK(&slot->replug, replug_work);
	rvd_vblank_init(slot);
	rvd_crc_init(slot);

	slot->primary = plane_init(rvd, index, DRM_PLANE_TYPE_PRIMARY, modifiers);
	if (IS_ERR(slot->primary))
		return PTR_ERR(slot->primary);
	drm_plane_enable_fb_damage_clips(slot->primary);
	ret = drm_plane_create_rotation_property(slot->primary, DRM_MODE_ROTATE_0,
						 DRM_MODE_ROTATE_MASK | DRM_MODE_REFLECT_MASK);
	if (ret)
		return ret;

	slot->cursor = plane_init(rvd, index, DRM_PLANE_TYPE_CURSOR, cursor_modifiers);
	if (IS_ERR(slot->cursor))
		return PTR_ERR(slot->cursor);

	ret = drmm_crtc_init_with_planes(drm, &slot->crtc, slot->primary, slot->cursor,
					 &crtc_funcs, NULL);
	if (ret)
		return ret;
	drm_crtc_helper_add(&slot->crtc, &crtc_helper_funcs);
	drm_crtc_enable_color_mgmt(&slot->crtc, COLOR_LUT_SIZE, true, COLOR_LUT_SIZE);
	ret = drm_mode_crtc_set_gamma_size(&slot->crtc, LEGACY_LUT_SIZE);
	if (ret)
		return ret;

	ret = drmm_encoder_init(drm, &slot->encoder, NULL, DRM_MODE_ENCODER_VIRTUAL, NULL);
	if (ret)
		return ret;
	slot->encoder.possible_crtcs = BIT(index);
	slot->encoder.possible_clones = BIT(index);

	ret = drmm_connector_init(drm, connector, &connector_funcs, DRM_MODE_CONNECTOR_VIRTUAL, NULL);
	if (ret)
		return ret;
	drm_connector_helper_add(connector, &connector_helper_funcs);
	connector->polled = DRM_CONNECTOR_POLL_HPD;
	connector->status = connector_status_disconnected;
	ret = drm_connector_attach_encoder(connector, &slot->encoder);
	if (ret)
		return ret;
	/* Virtual connectors do not get one by default. */
	drm_connector_attach_edid_property(connector);
	ret = drm_mode_create_hdmi_colorspace_property(connector, 0);
	if (ret)
		return ret;
	ret = drm_connector_attach_colorspace_property(connector);
	if (ret)
		return ret;
	drm_connector_attach_hdr_output_metadata_property(connector);
	/* The next one writes its default into the state. */
	drm_atomic_helper_connector_reset(connector);
	ret = drm_connector_attach_max_bpc_property(connector, 8, RVD_MAX_BPC);
	if (ret)
		return ret;
	return drm_connector_attach_vrr_capable_property(connector);
}

int rvd_kms_init(struct rvd_device *rvd)
{
	struct drm_device *drm = &rvd->drm;
	u64 *modifiers;
	int ret;

	ret = drmm_mode_config_init(drm);
	if (ret)
		return ret;
	drm->mode_config.min_width = 1;
	drm->mode_config.min_height = 1;
	drm->mode_config.max_width = RVD_MAX_SIZE;
	drm->mode_config.max_height = RVD_MAX_SIZE;
	drm->mode_config.cursor_width = RVD_MAX_CURSOR;
	drm->mode_config.cursor_height = RVD_MAX_CURSOR;
	drm->mode_config.preferred_depth = 24;
	drm->mode_config.funcs = &mode_config_funcs;

	modifiers = primary_modifiers();
	if (!modifiers)
		return -ENOMEM;
	for (u32 i = 0; i < RVD_SLOTS && !ret; i++)
		ret = slot_init(rvd, i, modifiers);
	kfree(modifiers);
	if (ret)
		return ret;

	/* The counter and its timestamps are exact, so idle timers stop at once. */
	drm->max_vblank_count = U32_MAX;
	drm->vblank_disable_immediate = true;
	ret = drm_vblank_init(drm, RVD_SLOTS);
	if (ret)
		return ret;
	drm_mode_config_reset(drm);
	return 0;
}

/*
 * No compositor is left: nobody remembers an earlier monitor, and the next one
 * does not inherit rotation, colour or HDR settings that it may not know of.
 */
void rvd_kms_forget(struct rvd_device *rvd)
{
	struct drm_modeset_acquire_ctx ctx;
	struct drm_device *drm = &rvd->drm;
	bool lit = false;
	int ret;

	DRM_MODESET_LOCK_ALL_BEGIN(drm, ctx, 0, ret);
	for (u32 i = 0; i < RVD_SLOTS; i++)
		lit |= rvd->slots[i].crtc.state->enable;
	if (!lit) {
		drm_mode_config_reset(drm);
		for (u32 i = 0; i < RVD_SLOTS; i++) {
			struct drm_connector_state *state = rvd->slots[i].connector.state;

			state->max_requested_bpc = RVD_MAX_BPC;
			state->max_bpc = RVD_MAX_BPC;
		}
	}
	DRM_MODESET_LOCK_ALL_END(drm, ctx, ret);

	for (u32 i = 0; i < RVD_SLOTS; i++) {
		struct rvd_slot *slot = &rvd->slots[i];
		unsigned long flags;

		spin_lock_irqsave(&slot->lock, flags);
		slot->stale = false;
		slot->hide = false;
		slot->probed = false;
		spin_unlock_irqrestore(&slot->lock, flags);
	}
}

/* After the last commit, when no display is plugged in any more */
void rvd_kms_fini(struct rvd_device *rvd)
{
	for (u32 i = 0; i < RVD_SLOTS; i++) {
		struct rvd_slot *slot = &rvd->slots[i];
		struct rvd_scanout *scan = &slot->scan;

		cancel_work_sync(&slot->replug);
		rvd_crc_fini(slot);
		rvd_frame_put(scan->frame);
		scan->frame = NULL;
		rvd_image_put(scan->image);
		scan->image = NULL;
		drm_property_blob_put(scan->degamma);
		drm_property_blob_put(scan->ctm);
		drm_property_blob_put(scan->gamma);
		scan->degamma = NULL;
		scan->ctm = NULL;
		scan->gamma = NULL;
	}
}

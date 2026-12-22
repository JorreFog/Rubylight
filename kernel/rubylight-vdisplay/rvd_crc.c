// SPDX-License-Identifier: GPL-2.0-only
/*
 * CRCs of the picture on a display, through DRM's debugfs interface. Tests use
 * them to check what the consumer should show: crop, scale and rotation applied
 * and the cursor blended, then degamma, CTM and gamma, in 8 bits per channel.
 */
#include <linux/crc32.h>
#include <linux/mm.h>

#include <drm/drm_blend.h>
#include <drm/drm_color_mgmt.h>
#include <drm/drm_debugfs_crc.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_property.h>
#include <drm/drm_vblank.h>

#include "rvd_drv.h"

struct source {
	const u8 *data;
	u32 pitch;
	u32 format;
	u32 cpp;
};

static u8 half_to_u8(u16 half)
{
	u32 exp = (half >> 10) & 0x1f, value;

	if (half & 0x8000 || exp < 1)
		return 0;
	if (exp >= 15)
		return 255;
	/* 1.mantissa * 2^(exp - 15) * 255, rounded */
	value = ((half & 0x3ff) | 0x400) * 255;
	return (value + (1 << (24 - exp))) >> (25 - exp);
}

static u32 rgb(u32 r, u32 g, u32 b)
{
	return r << 16 | g << 8 | b;
}

static u32 read_pixel(const struct source *src, u32 x, u32 y)
{
	const void *at = src->data + (size_t)y * src->pitch + (size_t)x * src->cpp;
	const u16 *wide = at;
	u32 px;

	switch (src->format) {
	case DRM_FORMAT_RGB565:
		px = *wide;
		return rgb((px >> 11) * 255 / 31, ((px >> 5) & 63) * 255 / 63, (px & 31) * 255 / 31);
	case DRM_FORMAT_XBGR8888:
	case DRM_FORMAT_ABGR8888:
		px = *(const u32 *)at;
		return rgb(px & 0xff, (px >> 8) & 0xff, (px >> 16) & 0xff);
	case DRM_FORMAT_XRGB2101010:
	case DRM_FORMAT_ARGB2101010:
		px = *(const u32 *)at;
		return rgb((px >> 22) & 0xff, (px >> 12) & 0xff, (px >> 2) & 0xff);
	case DRM_FORMAT_XBGR2101010:
	case DRM_FORMAT_ABGR2101010:
		px = *(const u32 *)at;
		return rgb((px >> 2) & 0xff, (px >> 12) & 0xff, (px >> 22) & 0xff);
	case DRM_FORMAT_XRGB16161616F:
	case DRM_FORMAT_ARGB16161616F:
		return rgb(half_to_u8(wide[2]), half_to_u8(wide[1]), half_to_u8(wide[0]));
	case DRM_FORMAT_XBGR16161616F:
	case DRM_FORMAT_ABGR16161616F:
		return rgb(half_to_u8(wide[0]), half_to_u8(wide[1]), half_to_u8(wide[2]));
	case DRM_FORMAT_XRGB16161616:
	case DRM_FORMAT_ARGB16161616:
		return rgb(wide[2] >> 8, wide[1] >> 8, wide[0] >> 8);
	case DRM_FORMAT_XBGR16161616:
	case DRM_FORMAT_ABGR16161616:
		return rgb(wide[0] >> 8, wide[1] >> 8, wide[2] >> 8);
	default:
		return *(const u32 *)at & 0xffffff;
	}
}

/* One row of the display from the primary plane */
static void compose_row(const struct rvd_frame *frame, const struct source *src, u32 y, u32 *row)
{
	const struct drm_rect *dst = &frame->dst;
	bool plain = frame->rotation == DRM_MODE_ROTATE_0 &&
		     drm_rect_width(&frame->src) >> 16 == drm_rect_width(dst) &&
		     drm_rect_height(&frame->src) >> 16 == drm_rect_height(dst);
	struct drm_rect rotated = frame->src;
	s32 x, sx, sy;

	memset(row, 0, frame->mode_width * 4);
	if ((s32)y < dst->y1 || (s32)y >= dst->y2)
		return;

	if (plain && (src->format == DRM_FORMAT_XRGB8888 || src->format == DRM_FORMAT_ARGB8888)) {
		memcpy(row + dst->x1, src->data + ((frame->src.y1 >> 16) + y - dst->y1) * src->pitch +
				      (frame->src.x1 >> 16) * 4, drm_rect_width(dst) * 4);
		for (x = dst->x1; x < dst->x2; x++)
			row[x] &= 0xffffff;
		return;
	}

	drm_rect_rotate(&rotated, frame->fb->width << 16, frame->fb->height << 16, frame->rotation);
	for (x = dst->x1; x < dst->x2; x++) {
		struct drm_rect px;

		sx = rotated.x1 + mul_u64_u32_div(2 * (x - dst->x1) + 1, drm_rect_width(&rotated),
						  2 * drm_rect_width(dst));
		sy = rotated.y1 + mul_u64_u32_div(2 * (y - dst->y1) + 1, drm_rect_height(&rotated),
						  2 * drm_rect_height(dst));
		drm_rect_init(&px, sx >> 16, sy >> 16, 1, 1);
		drm_rect_rotate_inv(&px, frame->fb->width, frame->fb->height, frame->rotation);
		row[x] = read_pixel(src, px.x1, px.y1);
	}
}

static void blend_cursor(const struct rvd_crc_job *job, u32 y, u32 *row)
{
	const struct rvd_image *image = job->image;
	s32 line = (s32)y - job->cursor_y;

	if (!image || line < 0 || line >= image->height)
		return;
	for (u32 i = 0; i < image->width; i++) {
		s32 x = job->cursor_x + (s32)i;
		u32 px, keep, out = 0;

		if (x < 0 || x >= job->frame->mode_width)
			continue;
		px = ((const u32 *)image->data)[line * image->width + i];
		keep = 255 - (px >> 24);
		for (u32 shift = 0; shift < 24; shift += 8) {
			u32 under = DIV_ROUND_CLOSEST(((row[x] >> shift) & 0xff) * keep, 255);

			out |= min(((px >> shift) & 0xff) + under, 255U) << shift;
		}
		row[x] = out;
	}
}

/* A LUT entry for a 16 bit value, interpolated as hardware does */
static u32 look_up(const struct drm_property_blob *blob, u32 channel, u32 value)
{
	const struct drm_color_lut *lut = blob->data;
	u32 last = drm_color_lut_size(blob) - 1;
	u64 at = (u64)value * last;
	u32 index = div_u64(at, 0xffff), part = at - (u64)index * 0xffff;
	const u16 *low = &lut[index].red + channel;
	const u16 *high = &lut[min(index + 1, last)].red + channel;

	return div_u64((u64)*low * (0xffff - part) + (u64)*high * part + 0x7fff, 0xffff);
}

/* One coefficient times a value; S31.32 sign and magnitude */
static s64 scale(u64 coefficient, u32 value)
{
	u64 magnitude = min(coefficient & ~BIT_ULL(63), 1ULL << 44);
	s64 product = (magnitude >> 12) * value;

	return coefficient >> 63 ? -product : product;
}

static void apply_color(const struct rvd_crc_job *job, u32 *row)
{
	const struct drm_color_ctm *ctm = job->ctm ? job->ctm->data : NULL;

	if (!job->degamma && !ctm && !job->gamma)
		return;
	for (u32 x = 0; x < job->frame->mode_width; x++) {
		u32 in[3], px[3], out = 0;

		for (u32 i = 0; i < 3; i++) {
			in[i] = ((row[x] >> (16 - 8 * i)) & 0xff) * 257;
			if (job->degamma)
				in[i] = look_up(job->degamma, i, in[i]);
		}
		for (u32 i = 0; i < 3; i++) {
			px[i] = in[i];
			if (ctm) {
				s64 sum = scale(ctm->matrix[3 * i], in[0]) +
					  scale(ctm->matrix[3 * i + 1], in[1]) +
					  scale(ctm->matrix[3 * i + 2], in[2]);

				px[i] = clamp((sum + (1 << 19)) >> 20, 0LL, 0xffffLL);
			}
			if (job->gamma)
				px[i] = look_up(job->gamma, i, px[i]);
			out |= DIV_ROUND_CLOSEST(px[i], 257) << (16 - 8 * i);
		}
		row[x] = out;
	}
}

static int compute(const struct rvd_crc_job *job, u32 *value)
{
	const struct drm_framebuffer *fb = job->frame->fb;
	struct source src = {
		.pitch = fb->pitches[0],
		.format = fb->format->format,
		.cpp = fb->format->cpp[0],
	};
	struct iosys_map map;
	u32 crc = ~0, *row;	/* so that black is not 0 */
	int ret;

	if (fb->modifier != DRM_FORMAT_MOD_LINEAR)
		return -EOPNOTSUPP;
	row = kvmalloc_array(job->frame->mode_width, 4, GFP_KERNEL);
	if (!row)
		return -ENOMEM;
	ret = drm_gem_vmap(fb->obj[0], &map);
	if (ret)
		goto free;
	ret = map.is_iomem ? -EOPNOTSUPP : rvd_gem_begin_read(fb->obj[0]);
	if (ret)
		goto unmap;

	src.data = map.vaddr + fb->offsets[0];
	for (u32 y = 0; y < job->frame->mode_height; y++) {
		compose_row(job->frame, &src, y, row);
		blend_cursor(job, y, row);
		apply_color(job, row);
		crc = crc32_le(crc, (const u8 *)row, job->frame->mode_width * 4);
		cond_resched();
	}
	*value = crc;
	rvd_gem_end_read(fb->obj[0]);
unmap:
	drm_gem_vunmap(fb->obj[0], &map);
free:
	kvfree(row);
	return ret;
}

/* DRM keeps 128 entries for a reader. */
#define MAX_FILL	32

static void job_put(struct rvd_crc_job *job)
{
	rvd_frame_put(job->frame);
	rvd_image_put(job->image);
	drm_property_blob_put(job->degamma);
	drm_property_blob_put(job->ctm);
	drm_property_blob_put(job->gamma);
	memset(job, 0, sizeof(*job));
}

static bool same_picture(const struct rvd_crc_job *a, const struct rvd_crc_job *b)
{
	return a->frame == b->frame && a->image == b->image && a->cursor_x == b->cursor_x &&
	       a->cursor_y == b->cursor_y && a->degamma == b->degamma && a->ctm == b->ctm &&
	       a->gamma == b->gamma;
}

static void add_entry(struct rvd_slot *slot, u32 count)
{
	u32 none = 0;

	drm_crtc_add_crc_entry(&slot->crtc, true, count, slot->crc.valid ? &slot->crc.value : &none);
}

static void crc_work(struct work_struct *work)
{
	struct rvd_slot *slot = container_of(work, struct rvd_slot, crc.work);
	struct rvd_crc *crc = &slot->crc;
	struct rvd_crc_job job;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	job = crc->pending;
	memset(&crc->pending, 0, sizeof(crc->pending));
	crc->queued = false;
	spin_unlock_irqrestore(&slot->lock, flags);
	if (!job.frame)
		return;

	/* The timer ran late: until this job's vblank the last picture was shown. */
	if (crc->last.frame && !job.gap && job.first - crc->last.count <= MAX_FILL)
		while (++crc->last.count != job.first)
			add_entry(slot, crc->last.count);

	if (!crc->valid || !same_picture(&job, &crc->last))
		crc->valid = !compute(&job, &crc->value);
	swap(crc->last, job);
	job_put(&job);
	if (crc->last.count - crc->last.first >= MAX_FILL)
		crc->last.first = crc->last.count;
	for (u32 count = crc->last.first; count != crc->last.count + 1; count++)
		add_entry(slot, count);
}

static void blob_get(struct drm_property_blob *blob)
{
	if (blob)
		drm_property_blob_get(blob);
}

/* From the vblank timer: note what is on the screen now. */
void rvd_crc_vblank(struct rvd_slot *slot, u32 count)
{
	struct rvd_crc *crc = &slot->crc;
	struct rvd_crc_job now = {};
	unsigned long flags;

	if (!READ_ONCE(crc->enabled))
		return;
	spin_lock_irqsave(&slot->lock, flags);
	if (crc->enabled && slot->scan.frame) {
		now.frame = slot->scan.frame;
		if (slot->scan.cursor_visible)
			now.image = slot->scan.image;
		now.cursor_x = slot->scan.cursor_x;
		now.cursor_y = slot->scan.cursor_y;
		now.degamma = slot->scan.degamma;
		now.ctm = slot->scan.ctm;
		now.gamma = slot->scan.gamma;
		now.first = count;
		now.count = count;
		now.gap = crc->lost;
		if (!crc->queued) {
			rvd_frame_get(now.frame);
			if (now.image)
				rvd_image_get(now.image);
			blob_get(now.degamma);
			blob_get(now.ctm);
			blob_get(now.gamma);
			crc->pending = now;
			crc->queued = true;
			crc->lost = false;
			queue_work(slot->rvd->commits, &crc->work);
		} else if (!crc->lost && same_picture(&now, &crc->pending)) {
			crc->pending.count = count;
		} else {
			/* More pictures than the work can keep up with; this one goes unreported. */
			crc->lost = true;
		}
	}
	spin_unlock_irqrestore(&slot->lock, flags);
}

static void crc_stop(struct rvd_slot *slot)
{
	struct rvd_crc *crc = &slot->crc;
	unsigned long flags;

	spin_lock_irqsave(&slot->lock, flags);
	crc->enabled = false;
	spin_unlock_irqrestore(&slot->lock, flags);
	cancel_work_sync(&crc->work);
	crc->queued = false;
	crc->lost = false;
	job_put(&crc->pending);
	job_put(&crc->last);
	crc->valid = false;
}

void rvd_crc_init(struct rvd_slot *slot)
{
	INIT_WORK(&slot->crc.work, crc_work);
}

void rvd_crc_fini(struct rvd_slot *slot)
{
	crc_stop(slot);
}

#ifdef CONFIG_DEBUG_FS

static const char *const sources[] = { "auto" };

const char *const *rvd_get_crc_sources(struct drm_crtc *crtc, size_t *count)
{
	*count = ARRAY_SIZE(sources);
	return sources;
}

int rvd_verify_crc_source(struct drm_crtc *crtc, const char *source, size_t *count)
{
	if (source && strcmp(source, "auto"))
		return -EINVAL;
	*count = 1;
	return 0;
}

int rvd_set_crc_source(struct drm_crtc *crtc, const char *source)
{
	struct rvd_slot *slot = crtc_to_slot(crtc);
	unsigned long flags;

	if (source && strcmp(source, "auto"))
		return -EINVAL;
	if (!source) {
		if (slot->crc.enabled)
			drm_crtc_vblank_put(crtc);
		crc_stop(slot);
		return 0;
	}
	/* Keeps the vblank timer running. */
	if (!slot->crc.enabled) {
		int ret = drm_crtc_vblank_get(crtc);

		if (ret)
			return ret;
	}
	spin_lock_irqsave(&slot->lock, flags);
	slot->crc.enabled = true;
	spin_unlock_irqrestore(&slot->lock, flags);
	return 0;
}

#endif

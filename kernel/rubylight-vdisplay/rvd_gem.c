// SPDX-License-Identifier: GPL-2.0-only
/*
 * Buffers and framebuffers.
 *
 * Nothing here scans a buffer out, so an imported DMA-BUF is only referenced:
 * no attachment, no mapping. Attaching would make GPU drivers move a buffer
 * from video memory to system memory for a device that never reads it. The
 * consumer gets the very DMA-BUF the compositor's GPU exported, tiling and all.
 */
#include <linux/dma-buf.h>
#include <linux/slab.h>

#include <drm/drm_damage_helper.h>
#include <drm/drm_fourcc.h>
#include <drm/drm_gem_framebuffer_helper.h>
#include <drm/drm_gem_shmem_helper.h>
#include <drm/drm_print.h>
#include <drm/drm_prime.h>

#include "rvd_drv.h"

/* AMD GPUs import linear buffers only with rows of a multiple of 256 bytes. */
#define DUMB_PITCH_ALIGN	256

int rvd_dumb_create(struct drm_file *file, struct drm_device *dev,
		    struct drm_mode_create_dumb *args)
{
	struct drm_gem_shmem_object *shmem;
	u64 pitch, size;
	int ret;

	pitch = ALIGN(DIV_ROUND_UP_ULL((u64)args->width * args->bpp, 8), DUMB_PITCH_ALIGN);
	size = PAGE_ALIGN(pitch * args->height);
	if (!pitch || pitch > U32_MAX || !size || size > U32_MAX)
		return -EINVAL;
	shmem = drm_gem_shmem_create(dev, size);
	if (IS_ERR(shmem))
		return PTR_ERR(shmem);
	ret = drm_gem_handle_create(file, &shmem->base, &args->handle);
	/* The handle keeps it. */
	drm_gem_object_put(&shmem->base);
	args->pitch = pitch;
	args->size = size;
	return ret;
}

struct rvd_import {
	struct drm_gem_object base;
	struct dma_buf *dma_buf;
};

#define to_import(obj) container_of(obj, struct rvd_import, base)

static const struct drm_gem_object_funcs import_funcs;

static void import_free(struct drm_gem_object *obj)
{
	struct rvd_import *import = to_import(obj);

	drm_gem_object_release(obj);
	dma_buf_put(import->dma_buf);
	kfree(import);
}

static struct dma_buf *import_export(struct drm_gem_object *obj, int flags)
{
	struct dma_buf *dma_buf = to_import(obj)->dma_buf;

	get_dma_buf(dma_buf);
	return dma_buf;
}

/* Only for cursor images and CRCs, which the CPU reads. */
static int import_vmap(struct drm_gem_object *obj, struct iosys_map *map)
{
	return dma_buf_vmap(to_import(obj)->dma_buf, map);
}

static void import_vunmap(struct drm_gem_object *obj, struct iosys_map *map)
{
	dma_buf_vunmap(to_import(obj)->dma_buf, map);
}

/* Around CPU reads of a mapped buffer: waits for its writers, handles its caches. */
int rvd_gem_begin_read(struct drm_gem_object *obj)
{
	if (obj->funcs != &import_funcs)
		return 0;
	return dma_buf_begin_cpu_access(to_import(obj)->dma_buf, DMA_FROM_DEVICE);
}

void rvd_gem_end_read(struct drm_gem_object *obj)
{
	if (obj->funcs == &import_funcs)
		dma_buf_end_cpu_access(to_import(obj)->dma_buf, DMA_FROM_DEVICE);
}

static int import_mmap(struct drm_gem_object *obj, struct vm_area_struct *vma)
{
	int ret;

	/* The exporter's mapping replaces ours, with its own references. */
	vma->vm_private_data = NULL;
	ret = dma_buf_mmap(to_import(obj)->dma_buf, vma, 0);
	if (!ret)
		drm_gem_object_put(obj);
	return ret;
}

static const struct drm_gem_object_funcs import_funcs = {
	.free = import_free,
	.export = import_export,
	.vmap = import_vmap,
	.vunmap = import_vunmap,
	.mmap = import_mmap,
};

struct drm_gem_object *rvd_gem_prime_import(struct drm_device *dev,
					    struct dma_buf *dma_buf)
{
	struct rvd_import *import;
	struct drm_gem_object *obj;

	if (drm_gem_is_prime_exported_dma_buf(dev, dma_buf)) {
		obj = dma_buf->priv;
		drm_gem_object_get(obj);
		return obj;
	}

	import = kzalloc(sizeof(*import), GFP_KERNEL);
	if (!import)
		return ERR_PTR(-ENOMEM);
	get_dma_buf(dma_buf);
	import->dma_buf = dma_buf;
	import->base.funcs = &import_funcs;
	drm_gem_private_object_init(dev, &import->base, dma_buf->size);
	/* Rendering is tracked where the exporter tracks it. */
	import->base.resv = dma_buf->resv;
	return &import->base;
}

/*
 * Layouts a framebuffer may have. The consumer needs one DMA-BUF per colour
 * plane, so compressed layouts with metadata planes are refused; every other
 * layout of the usual GPUs passes through, since only the consumer reads it.
 */
bool rvd_modifier_known(u64 modifier)
{
	if (modifier == DRM_FORMAT_MOD_LINEAR)
		return true;

	switch (fourcc_mod_get_vendor(modifier)) {
	case DRM_FORMAT_MOD_VENDOR_AMD:
		return !AMD_FMT_MOD_GET(DCC, modifier);
	case DRM_FORMAT_MOD_VENDOR_NVIDIA:
		/* Block linear without compression */
		return (modifier & 0x10) && !((modifier >> 23) & 0x7);
	case DRM_FORMAT_MOD_VENDOR_INTEL:
		return modifier == I915_FORMAT_MOD_X_TILED ||
		       modifier == I915_FORMAT_MOD_Y_TILED ||
		       modifier == I915_FORMAT_MOD_Yf_TILED ||
		       modifier == I915_FORMAT_MOD_4_TILED;
	default:
		return false;
	}
}

static void fb_destroy(struct drm_framebuffer *base)
{
	struct rvd_fb *fb = to_rvd_fb(base);
	unsigned int i;

	for (i = 0; i < ARRAY_SIZE(fb->dmabuf); i++)
		if (fb->dmabuf[i])
			dma_buf_put(fb->dmabuf[i]);
	for (i = 0; i < base->format->num_planes; i++)
		drm_gem_object_put(base->obj[i]);
	drm_framebuffer_cleanup(base);
	mutex_destroy(&fb->export_lock);
	kfree(fb);
}

static const struct drm_framebuffer_funcs fb_funcs = {
	.destroy = fb_destroy,
	.create_handle = drm_gem_fb_create_handle,
	.dirty = drm_atomic_helper_dirtyfb,
};

struct drm_framebuffer *rvd_fb_create(struct drm_device *dev, struct drm_file *file,
				      const struct drm_format_info *info,
				      const struct drm_mode_fb_cmd2 *cmd)
{
	struct rvd_fb *fb;
	unsigned int i;
	int ret;

	/* The helper below checks sizes in 32 bits. */
	for (i = 0; i < info->num_planes; i++) {
		u64 end = (u64)cmd->pitches[i] * cmd->height + cmd->offsets[i];

		if (end > U32_MAX) {
			drm_dbg_kms(dev, "framebuffer plane %u ends at %llu\n", i, end);
			return ERR_PTR(-EINVAL);
		}
	}

	fb = kzalloc(sizeof(*fb), GFP_KERNEL);
	if (!fb)
		return ERR_PTR(-ENOMEM);
	mutex_init(&fb->export_lock);
	fb->id = atomic64_inc_return(&to_rvd(dev)->next_fb);

	ret = drm_gem_fb_init_with_funcs(dev, &fb->base, file, info, cmd, &fb_funcs);
	if (ret) {
		mutex_destroy(&fb->export_lock);
		kfree(fb);
		return ERR_PTR(ret);
	}
	return &fb->base;
}

bool rvd_fb_imported(const struct drm_framebuffer *fb)
{
	return fb->obj[0]->funcs == &import_funcs;
}

/* References to the DMA-BUFs behind a framebuffer; the same ones every time. */
int rvd_fb_export(struct rvd_fb *fb, struct dma_buf *out[RVD_MAX_PLANES])
{
	unsigned int i, planes = fb->base.format->num_planes;
	int ret = 0;

	BUILD_BUG_ON(RVD_MAX_PLANES != DRM_FORMAT_MAX_PLANES);

	mutex_lock(&fb->export_lock);
	for (i = 0; i < planes; i++) {
		struct drm_gem_object *obj = fb->base.obj[i];
		struct dma_buf *dma_buf = fb->dmabuf[i];

		if (!dma_buf) {
			/* Read-only: the consumer has no business in the picture. */
			if (obj->funcs->export)
				dma_buf = obj->funcs->export(obj, O_RDONLY | O_CLOEXEC);
			else
				dma_buf = drm_gem_prime_export(obj, O_RDONLY | O_CLOEXEC);
			if (IS_ERR(dma_buf)) {
				ret = PTR_ERR(dma_buf);
				break;
			}
			fb->dmabuf[i] = dma_buf;
		}
		get_dma_buf(dma_buf);
		out[i] = dma_buf;
	}
	mutex_unlock(&fb->export_lock);

	if (ret) {
		while (i--) {
			dma_buf_put(out[i]);
			out[i] = NULL;
		}
		return ret;
	}
	return planes;
}

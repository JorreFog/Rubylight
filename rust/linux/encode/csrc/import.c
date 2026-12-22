#define VK_NO_PROTOTYPES
#include "import.h"
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <sys/stat.h>
#include <unistd.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_drm.h>
#include <libavutil/hwcontext_vulkan.h>
#include <libavutil/mem.h>

#define FUNCTIONS(X) \
	X(CreateImage) X(DestroyImage) X(GetImageMemoryRequirements) X(GetMemoryFdPropertiesKHR) X(AllocateMemory) \
	X(FreeMemory) X(BindImageMemory) X(CreateSemaphore) X(DestroySemaphore)
#define NVIDIA 0x10de
/* As many buffers as a screen cast may have, and for how many pictures an unused one stays */
#define KEPT 16
#define STALE 240

/* A buffer of the compositor's that stays imported */
struct kept {
	AVFrame *picture;
	int fd;                 /* keeps the buffer, and so its number, from being used for another one */
	dev_t device;
	ino_t number;
	ptrdiff_t offset, pitch;
	uint64_t modifier, used;
};

struct rl_import {
	AVBufferRef *frames;
	AVVulkanDeviceContext *vk;
	VkPhysicalDeviceMemoryProperties memory;
	struct kept kept[KEPT];
	uint64_t pictures;
#define X(name) PFN_vk##name name;
	FUNCTIONS(X)
#undef X
};

/* What a picture needs to go: it may outlive the importer. */
struct owner {
	AVBufferRef *frames;
	PFN_vkDestroyImage DestroyImage;
	PFN_vkFreeMemory FreeMemory;
	PFN_vkDestroySemaphore DestroySemaphore;
};

struct rl_import *rl_import_open(AVBufferRef *frames, int *ret)
{
	AVVulkanDeviceContext *vk = ((AVHWFramesContext *)frames->data)->device_ctx->hwctx;
	PFN_vkGetPhysicalDeviceProperties properties =
		(PFN_vkGetPhysicalDeviceProperties)vk->get_proc_addr(vk->inst, "vkGetPhysicalDeviceProperties");
	PFN_vkGetPhysicalDeviceMemoryProperties memory =
		(PFN_vkGetPhysicalDeviceMemoryProperties)vk->get_proc_addr(vk->inst, "vkGetPhysicalDeviceMemoryProperties");
	PFN_vkGetDeviceProcAddr get = (PFN_vkGetDeviceProcAddr)vk->get_proc_addr(vk->inst, "vkGetDeviceProcAddr");
	VkPhysicalDeviceProperties gpu;
	struct rl_import *m;

	*ret = AVERROR(ENOSYS);
	if (!properties || !memory || !get) return NULL;
	properties(vk->phys_dev, &gpu);
	*ret = 0;
	if (gpu.vendorID != NVIDIA) return NULL;
	m = av_mallocz(sizeof(*m));
	if (!m || !(m->frames = av_buffer_ref(frames))) {
		*ret = AVERROR(ENOMEM);
		goto fail;
	}
	m->vk = vk;
	memory(vk->phys_dev, &m->memory);
	*ret = AVERROR(ENOSYS);
#define X(name) if (!(m->name = (PFN_vk##name)get(vk->act_dev, "vk" #name))) goto fail;
	FUNCTIONS(X)
#undef X
	*ret = 0;
	return m;
fail:
	rl_import_close(m);
	return NULL;
}

static void forget(struct kept *k)
{
	if (!k->picture) return;
	av_frame_free(&k->picture);
	close(k->fd);
}

void rl_import_close(struct rl_import *m)
{
	if (!m) return;
	for (int i = 0; i < KEPT; i++) forget(&m->kept[i]);
	av_buffer_unref(&m->frames);
	av_free(m);
}

/* FFmpeg has no call for what av_vk_frame_alloc() makes: a part of its own, with only a lock in it. */
static void discard(AVVkFrame *f)
{
	if (f) av_free(f->internal);
	av_free(f);
}

/* The converter keeps a picture until the GPU is done with it, so nothing uses it here. */
static void release(void *opaque, uint8_t *data)
{
	struct owner *o = opaque;
	AVVkFrame *f = (AVVkFrame *)data;
	const AVVulkanDeviceContext *vk = ((AVHWFramesContext *)o->frames->data)->device_ctx->hwctx;

	if (f->sem[0]) o->DestroySemaphore(vk->act_dev, f->sem[0], vk->alloc);
	if (f->img[0]) o->DestroyImage(vk->act_dev, f->img[0], vk->alloc);
	if (f->mem[0]) o->FreeMemory(vk->act_dev, f->mem[0], vk->alloc);
	discard(f);
	av_buffer_unref(&o->frames);
	av_free(o);
}

/* An empty picture in `to`, which frees whatever is put into it. */
static AVVkFrame *empty(struct rl_import *m, AVFrame *to)
{
	struct owner *o = av_mallocz(sizeof(*o));
	AVVkFrame *f = av_vk_frame_alloc();

	if (!o || !f || !(o->frames = av_buffer_ref(m->frames))) goto fail;
	o->DestroyImage = m->DestroyImage;
	o->FreeMemory = m->FreeMemory;
	o->DestroySemaphore = m->DestroySemaphore;
	to->buf[0] = av_buffer_create((uint8_t *)f, sizeof(*f), release, o, 0);
	if (!to->buf[0]) goto fail;
	to->data[0] = (uint8_t *)f;
	return f;
fail:
	if (o) av_buffer_unref(&o->frames);
	av_free(o);
	discard(f);
	return NULL;
}

static int memory_type(const struct rl_import *m, uint32_t allowed)
{
	int any = -1;
	for (uint32_t i = 0; i < m->memory.memoryTypeCount; i++) {
		if (!(allowed >> i & 1)) continue;
		if (m->memory.memoryTypes[i].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT) return (int)i;
		if (any < 0) any = (int)i;
	}
	return any;
}

static int import(struct rl_import *m, const AVFrame *from, AVFrame *to)
{
	const VkExternalMemoryHandleTypeFlagBits dmabuf = VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT;
	const AVVulkanFramesContext *frames = ((AVHWFramesContext *)m->frames->data)->hwctx;
	const AVDRMFrameDescriptor *drm = (const AVDRMFrameDescriptor *)from->data[0];
	const AVDRMPlaneDescriptor *plane = &drm->layers[0].planes[0];
	const VkSubresourceLayout layout = { .offset = plane->offset, .rowPitch = plane->pitch };
	const VkImageDrmFormatModifierExplicitCreateInfoEXT modifier = {
		.sType = VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
		.drmFormatModifier = drm->objects[0].format_modifier, .drmFormatModifierPlaneCount = 1, .pPlaneLayouts = &layout };
	const VkExternalMemoryImageCreateInfo external = {
		.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO, .pNext = &modifier, .handleTypes = dmabuf };
	const VkSemaphoreTypeCreateInfo timeline = {
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, .semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE };
	VkMemoryFdPropertiesKHR usable = { .sType = VK_STRUCTURE_TYPE_MEMORY_FD_PROPERTIES_KHR };
	VkMemoryRequirements needs;
	AVVkFrame *f;
	int type, fd;

	if (!(f = empty(m, to))) return AVERROR(ENOMEM);
	f->tiling = VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT;
	if (m->CreateImage(m->vk->act_dev, &(VkImageCreateInfo){
		.sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .pNext = &external, .imageType = VK_IMAGE_TYPE_2D,
		.format = frames->format[0], .extent = { (uint32_t)from->width, (uint32_t)from->height, 1 }, .mipLevels = 1,
		.arrayLayers = 1, .samples = VK_SAMPLE_COUNT_1_BIT, .tiling = f->tiling, .usage = VK_IMAGE_USAGE_SAMPLED_BIT },
		m->vk->alloc, &f->img[0]) != VK_SUCCESS) return AVERROR_EXTERNAL;
	if (m->CreateSemaphore(m->vk->act_dev, &(VkSemaphoreCreateInfo){
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, .pNext = &timeline }, m->vk->alloc, &f->sem[0]) != VK_SUCCESS)
		return AVERROR_EXTERNAL;
	if (m->GetMemoryFdPropertiesKHR(m->vk->act_dev, dmabuf, drm->objects[0].fd, &usable) != VK_SUCCESS)
		return AVERROR_EXTERNAL;
	m->GetImageMemoryRequirements(m->vk->act_dev, f->img[0], &needs);
	type = memory_type(m, usable.memoryTypeBits & needs.memoryTypeBits);
	if (type < 0) return AVERROR(ENOSYS);
	/* Vulkan keeps the descriptor when the import succeeds. */
	fd = fcntl(drm->objects[0].fd, F_DUPFD_CLOEXEC, 3);
	if (fd < 0) return AVERROR(errno);
	if (m->AllocateMemory(m->vk->act_dev, &(VkMemoryAllocateInfo){
		.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = needs.size, .memoryTypeIndex = (uint32_t)type,
		.pNext = &(VkImportMemoryFdInfoKHR){
			.sType = VK_STRUCTURE_TYPE_IMPORT_MEMORY_FD_INFO_KHR, .handleType = dmabuf, .fd = fd,
			.pNext = &(VkMemoryDedicatedAllocateInfo){
				.sType = VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO, .image = f->img[0] } } },
		m->vk->alloc, &f->mem[0]) != VK_SUCCESS) {
		close(fd);
		return AVERROR_EXTERNAL;
	}
	f->size[0] = needs.size;
	if (m->BindImageMemory(m->vk->act_dev, f->img[0], f->mem[0], 0) != VK_SUCCESS) return AVERROR_EXTERNAL;
	return 0;
}

/* The compositor's few buffers come again and again, and importing one takes longer than the rest of a
 * picture's work on the CPU. */
int rl_import_run(struct rl_import *m, const AVFrame *from, AVFrame *to)
{
	const AVDRMFrameDescriptor *drm = (const AVDRMFrameDescriptor *)from->data[0];
	const AVDRMPlaneDescriptor *plane = &drm->layers[0].planes[0];
	struct pollfd written = { drm->objects[0].fd, POLLIN, 0 };
	struct kept *place = &m->kept[0], *found = NULL;
	struct stat buffer;
	AVVkFrame *f;
	int ret;

	while ((ret = poll(&written, 1, 1000)) < 0 && errno == EINTR);
	if (ret <= 0) return ret ? AVERROR(errno) : AVERROR(ETIMEDOUT);
	if (fstat(drm->objects[0].fd, &buffer) < 0) return AVERROR(errno);
	m->pictures++;
	for (int i = 0; i < KEPT; i++) {
		struct kept *k = &m->kept[i];
		if (k->picture && k->number == buffer.st_ino && k->device == buffer.st_dev && k->offset == plane->offset &&
		    k->pitch == plane->pitch && k->modifier == drm->objects[0].format_modifier) found = k;
		else if (k->picture && m->pictures - k->used > STALE) forget(k);
		if (place->picture && (!k->picture || k->used < place->used)) place = k;
	}
	if (!found) {
		AVFrame *picture = av_frame_alloc();
		const int fd = fcntl(drm->objects[0].fd, F_DUPFD_CLOEXEC, 3);
		ret = !picture ? AVERROR(ENOMEM) : fd < 0 ? AVERROR(errno) : import(m, from, picture);
		if (ret < 0) {
			av_frame_free(&picture);
			if (fd >= 0) close(fd);
			return ret;
		}
		forget(place);
		found = place;
		*found = (struct kept){ .picture = picture, .fd = fd, .device = buffer.st_dev, .number = buffer.st_ino,
			.offset = plane->offset, .pitch = plane->pitch, .modifier = drm->objects[0].format_modifier };
	}
	found->used = m->pictures;
	/* The compositor has drawn into it since: its picture is taken over anew, not discarded. */
	f = (AVVkFrame *)found->picture->data[0];
	f->layout[0] = VK_IMAGE_LAYOUT_GENERAL;
	f->queue_family[0] = VK_QUEUE_FAMILY_EXTERNAL;
	to->buf[0] = av_buffer_ref(found->picture->buf[0]);
	if (!to->buf[0]) return AVERROR(ENOMEM);
	to->data[0] = found->picture->data[0];
	to->width = from->width;
	to->height = from->height;
	return 0;
}

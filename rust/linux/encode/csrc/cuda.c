#define VK_NO_PROTOTYPES
#include "cuda.h"
#include <dlfcn.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <libavutil/error.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_vulkan.h>
#include <libavutil/mem.h>
/* CUDA's types, which libavutil's header would take from NVIDIA's toolkit */
#include "dynlink_cuda.h"
#include <libavutil/hwcontext_cuda.h>

/* One is enough, as an encoder gives its picture back before it returns; not so after an error. */
#define PICTURES 3
#define VULKAN_FUNCTIONS(X) \
	X(CreateBuffer) X(DestroyBuffer) X(GetBufferMemoryRequirements) X(AllocateMemory) X(FreeMemory) \
	X(BindBufferMemory) X(CreateSemaphore) X(DestroySemaphore) X(GetMemoryFdKHR) X(GetSemaphoreFdKHR)
#define CUDA_FUNCTIONS(X) \
	X(CtxPushCurrent_v2) X(CtxPopCurrent_v2) X(ImportExternalMemory) X(DestroyExternalMemory) \
	X(ExternalMemoryGetMappedBuffer) X(ImportExternalSemaphore) X(DestroyExternalSemaphore) \
	X(WaitExternalSemaphoresAsync)

struct rl_cuda {
	AVBufferRef *vulkan, *device, *frames;
	AVVulkanDeviceContext *vk;
	AVCUDADeviceContext *cuda;
	void *library;
	struct { VkBuffer buffer; VkDeviceMemory memory; CUexternalMemory shared; CUdeviceptr at; } pictures[PICTURES];
	unsigned next;
	VkSemaphore done;
	CUexternalSemaphore shared_done;
	uint64_t value;
	uint32_t pitch;
	size_t size;
	int rows, planes;
#define X(name) PFN_vk##name vk##name;
	VULKAN_FUNCTIONS(X)
#undef X
#define X(name) tcu##name *cu##name;
	CUDA_FUNCTIONS(X)
#undef X
};

static int share_semaphore(struct rl_cuda *c)
{
	const VkExternalSemaphoreHandleTypeFlagBits type = VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT;
	const VkExportSemaphoreCreateInfo exported = {
		.sType = VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO, .handleTypes = type };
	const VkSemaphoreTypeCreateInfo timeline = {
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_TYPE_CREATE_INFO, .pNext = &exported,
		.semaphoreType = VK_SEMAPHORE_TYPE_TIMELINE };
	CUDA_EXTERNAL_SEMAPHORE_HANDLE_DESC handle = { .type = CU_EXTERNAL_SEMAPHORE_HANDLE_TYPE_TIMELINE_SEMAPHORE_FD };

	if (c->vkCreateSemaphore(c->vk->act_dev, &(VkSemaphoreCreateInfo){
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO, .pNext = &timeline }, c->vk->alloc, &c->done) != VK_SUCCESS ||
	    c->vkGetSemaphoreFdKHR(c->vk->act_dev, &(VkSemaphoreGetFdInfoKHR){
		.sType = VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR, .semaphore = c->done, .handleType = type },
		&handle.handle.fd) != VK_SUCCESS) return -1;
	/* CUDA keeps a descriptor that it takes. */
	if (c->cuImportExternalSemaphore(&c->shared_done, &handle) == CUDA_SUCCESS) return 0;
	close(handle.handle.fd);
	return -1;
}

static int share_picture(struct rl_cuda *c, int i)
{
	const VkExternalMemoryHandleTypeFlagBits type = VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
	const VkExternalMemoryBufferCreateInfo external = {
		.sType = VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO, .handleTypes = type };
	const VkExportMemoryAllocateInfo exported = {
		.sType = VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO, .handleTypes = type };
	PFN_vkGetPhysicalDeviceMemoryProperties properties =
		(PFN_vkGetPhysicalDeviceMemoryProperties)c->vk->get_proc_addr(c->vk->inst, "vkGetPhysicalDeviceMemoryProperties");
	CUDA_EXTERNAL_MEMORY_HANDLE_DESC handle = { .type = CU_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD };
	VkPhysicalDeviceMemoryProperties memory;
	VkMemoryRequirements needs;
	uint32_t kind = 0;

	if (!properties || c->vkCreateBuffer(c->vk->act_dev, &(VkBufferCreateInfo){
		.sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .pNext = &external, .size = c->size,
		.usage = VK_BUFFER_USAGE_STORAGE_BUFFER_BIT }, c->vk->alloc, &c->pictures[i].buffer) != VK_SUCCESS) return -1;
	c->vkGetBufferMemoryRequirements(c->vk->act_dev, c->pictures[i].buffer, &needs);
	properties(c->vk->phys_dev, &memory);
	while (kind < memory.memoryTypeCount && !(needs.memoryTypeBits >> kind & 1 &&
	       memory.memoryTypes[kind].propertyFlags & VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT)) kind++;
	if (kind == memory.memoryTypeCount || c->vkAllocateMemory(c->vk->act_dev, &(VkMemoryAllocateInfo){
		.sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .pNext = &exported, .allocationSize = needs.size,
		.memoryTypeIndex = kind }, c->vk->alloc, &c->pictures[i].memory) != VK_SUCCESS ||
	    c->vkBindBufferMemory(c->vk->act_dev, c->pictures[i].buffer, c->pictures[i].memory, 0) != VK_SUCCESS ||
	    c->vkGetMemoryFdKHR(c->vk->act_dev, &(VkMemoryGetFdInfoKHR){
		.sType = VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR, .memory = c->pictures[i].memory, .handleType = type },
		&handle.handle.fd) != VK_SUCCESS) return -1;
	handle.size = needs.size;
	if (c->cuImportExternalMemory(&c->pictures[i].shared, &handle) != CUDA_SUCCESS) {
		close(handle.handle.fd);
		return -1;
	}
	return c->cuExternalMemoryGetMappedBuffer(&c->pictures[i].at, c->pictures[i].shared,
						  &(CUDA_EXTERNAL_MEMORY_BUFFER_DESC){ .size = c->size }) == CUDA_SUCCESS ? 0 : -1;
}

struct rl_cuda *rl_cuda_open(AVBufferRef *vulkan, const struct rl_settings *s, enum AVPixelFormat format, char *error, size_t room)
{
	struct rl_cuda *c = av_mallocz(sizeof(*c));
	PFN_vkGetDeviceProcAddr get;
	AVHWFramesContext *frames;
	CUcontext current;
	int ret;

	if (!c || !(c->vulkan = av_buffer_ref(vulkan))) {
		snprintf(error, room, "no memory for the encoder");
		av_free(c);
		return NULL;
	}
	c->vk = ((AVHWDeviceContext *)vulkan->data)->hwctx;
	get = (PFN_vkGetDeviceProcAddr)c->vk->get_proc_addr(c->vk->inst, "vkGetDeviceProcAddr");
#define X(name) if (!get || !(c->vk##name = (PFN_vk##name)get(c->vk->act_dev, "vk" #name))) { \
		snprintf(error, room, "the Vulkan driver has no vk" #name); goto fail; }
	VULKAN_FUNCTIONS(X)
#undef X
	c->library = dlopen("libcuda.so.1", RTLD_NOW);
#define X(name) if (!c->library || !(c->cu##name = (tcu##name *)dlsym(c->library, "cu" #name))) { \
		snprintf(error, room, "NVIDIA's driver has no cu" #name); goto fail; }
	CUDA_FUNCTIONS(X)
#undef X
	ret = av_hwdevice_ctx_create_derived(&c->device, AV_HWDEVICE_TYPE_CUDA, vulkan, 0);
	if (ret >= 0 && !(c->frames = av_hwframe_ctx_alloc(c->device))) ret = AVERROR(ENOMEM);
	if (ret >= 0) {
		/* Never asked for a picture: it tells the encoder what ours are. */
		frames = (AVHWFramesContext *)c->frames->data;
		frames->format = AV_PIX_FMT_CUDA;
		frames->sw_format = format;
		frames->width = s->width;
		frames->height = s->height;
		ret = av_hwframe_ctx_init(c->frames);
	}
	if (ret < 0) {
		snprintf(error, room, "sharing pictures with CUDA: %s", av_err2str(ret));
		goto fail;
	}
	c->cuda = ((AVHWDeviceContext *)c->device->data)->hwctx;
	c->rows = s->height;
	c->planes = s->yuv444 ? 3 : 2;
	c->pitch = ((uint32_t)s->width * (s->ten_bit ? 2 : 1) + 255) & ~255u;
	c->size = (size_t)c->pitch * (s->yuv444 ? s->height * 3 : s->height + (s->height + 1) / 2);
	if (c->cuCtxPushCurrent_v2(c->cuda->cuda_ctx) != CUDA_SUCCESS) {
		snprintf(error, room, "CUDA does not start");
		goto fail;
	}
	ret = share_semaphore(c);
	for (int i = 0; i < PICTURES && ret >= 0; i++) ret = share_picture(c, i);
	c->cuCtxPopCurrent_v2(&current);
	if (ret >= 0) return c;
	snprintf(error, room, "sharing pictures with CUDA: the driver refuses");
fail:
	rl_cuda_close(c);
	return NULL;
}

void rl_cuda_close(struct rl_cuda *c)
{
	CUcontext current;

	if (!c) return;
	if (c->cuda && c->cuCtxPushCurrent_v2(c->cuda->cuda_ctx) == CUDA_SUCCESS) {
		for (int i = 0; i < PICTURES; i++)
			if (c->pictures[i].shared) c->cuDestroyExternalMemory(c->pictures[i].shared);
		if (c->shared_done) c->cuDestroyExternalSemaphore(c->shared_done);
		c->cuCtxPopCurrent_v2(&current);
	}
	for (int i = 0; i < PICTURES; i++) {
		if (c->pictures[i].buffer) c->vkDestroyBuffer(c->vk->act_dev, c->pictures[i].buffer, c->vk->alloc);
		if (c->pictures[i].memory) c->vkFreeMemory(c->vk->act_dev, c->pictures[i].memory, c->vk->alloc);
	}
	if (c->done) c->vkDestroySemaphore(c->vk->act_dev, c->done, c->vk->alloc);
	av_buffer_unref(&c->frames);
	av_buffer_unref(&c->device);
	av_buffer_unref(&c->vulkan);
	if (c->library) dlclose(c->library);
	av_free(c);
}

void rl_cuda_next(struct rl_cuda *c, struct rl_linear *to)
{
	c->next = (c->next + 1) % PICTURES;
	*to = (struct rl_linear){ .buffer = c->pictures[c->next].buffer, .done = c->done, .value = ++c->value, .pitch = c->pitch };
}

/* The memory stays ours. */
static void keep(void *opaque, uint8_t *data) { (void)opaque; (void)data; }

int rl_cuda_frame(struct rl_cuda *c, AVFrame *frame, char *error, size_t room)
{
	const CUDA_EXTERNAL_SEMAPHORE_WAIT_PARAMS until = { .params.fence.value = c->value };
	uint8_t *at = (uint8_t *)(uintptr_t)c->pictures[c->next].at;
	CUcontext current;
	int failed;

	if (c->cuCtxPushCurrent_v2(c->cuda->cuda_ctx) != CUDA_SUCCESS) {
		snprintf(error, room, "CUDA does not answer");
		return AVERROR_EXTERNAL;
	}
	/* NVENC takes its pictures in the order of this stream. */
	failed = c->cuWaitExternalSemaphoresAsync(&c->shared_done, &until, 1, c->cuda->stream) != CUDA_SUCCESS;
	c->cuCtxPopCurrent_v2(&current);
	if (failed) {
		snprintf(error, room, "CUDA does not wait for the conversion");
		return AVERROR_EXTERNAL;
	}
	frame->hw_frames_ctx = av_buffer_ref(c->frames);
	frame->buf[0] = av_buffer_create(at, c->size, keep, NULL, 0);
	if (!frame->hw_frames_ctx || !frame->buf[0]) {
		snprintf(error, room, "no memory for a picture");
		return AVERROR(ENOMEM);
	}
	frame->format = AV_PIX_FMT_CUDA;
	frame->width = ((AVHWFramesContext *)c->frames->data)->width;
	frame->height = c->rows;
	for (int i = 0; i < c->planes; i++) {
		frame->data[i] = at + (size_t)c->pitch * c->rows * i;
		frame->linesize[i] = (int)c->pitch;
	}
	return 0;
}

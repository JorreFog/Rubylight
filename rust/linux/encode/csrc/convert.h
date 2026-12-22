/* Converts RGB pictures to the encoder's format with a Vulkan compute shader.
 * Not scale_vulkan: since FFmpeg 9 it has no 4:2:0 output. */
#ifndef RL_CONVERT_H
#define RL_CONVERT_H
#include "encode.h"
#include <libavutil/frame.h>
#include <vulkan/vulkan_core.h>

struct rl_convert;
/* Where the planes go: an image for each, one image with all as Vulkan's encoder wants them, or a buffer,
 * which NVENC reads without a copy. */
enum rl_target { RL_IMAGES, RL_ONE_IMAGE, RL_BUFFER };
/* A buffer with rows of `pitch` bytes, a multiple of 8, and the planes one after the other. The timeline
 * semaphore `done` gets `value` when they are written. `host`: this device's own memory, for tests. */
struct rl_linear {
	VkBuffer buffer;
	VkSemaphore done;
	uint64_t value;
	uint32_t pitch;
	int host;
};
/* `device` is a Vulkan device of libavutil. On failure NULL, and the reason in `error`. */
struct rl_convert *rl_convert_open(AVBufferRef *device, const struct rl_settings *s, enum AVPixelFormat to,
				   enum rl_target target, char *error, size_t room);
/* 0 when the GPU hangs: then what it was given must stay as it is. */
int rl_convert_close(struct rl_convert *c);
/* Both are Vulkan pictures. Does not wait for the GPU: `to` carries the semaphore. */
int rl_convert_run(struct rl_convert *c, AVFrame *from, AVFrame *to, char *error, size_t room);
/* The same into a buffer, which nothing may use any more */
int rl_convert_to_buffer(struct rl_convert *c, AVFrame *from, const struct rl_linear *to, char *error, size_t room);
#endif

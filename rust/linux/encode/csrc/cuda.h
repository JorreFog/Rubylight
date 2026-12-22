/* Pictures that a Vulkan shader writes and NVENC reads where they are.
 * libavutil shares only images, which CUDA must copy for NVENC, and gives each to CUDA and back with a
 * submission of its own: 0.2 ms for a picture, and milliseconds when a game keeps the GPU busy. */
#ifndef RL_CUDA_H
#define RL_CUDA_H
#include <libavutil/frame.h>
#include "convert.h"

struct rl_cuda;
/* `vulkan` is a device of libavutil; CUDA is opened on the same GPU. On failure NULL, and the reason in `error`. */
struct rl_cuda *rl_cuda_open(AVBufferRef *vulkan, const struct rl_settings *s, enum AVPixelFormat format, char *error,
			     size_t room);
/* Only when neither the encoder nor the shader uses a picture any more */
void rl_cuda_close(struct rl_cuda *c);
/* Where the next picture goes */
void rl_cuda_next(struct rl_cuda *c, struct rl_linear *to);
/* That picture for NVENC, which waits on the GPU until it is written */
int rl_cuda_frame(struct rl_cuda *c, AVFrame *frame, char *error, size_t room);
#endif

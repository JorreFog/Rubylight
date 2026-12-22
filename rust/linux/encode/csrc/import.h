/* Reads a compositor's buffer in Vulkan on NVIDIA, in memory of its own ("dedicated").
 * FFmpeg does that only when the driver prefers it. For buffers of up to 2560x1600 NVIDIA's (seen with
 * 620.85.02) does not, and then it sometimes fails to map one ("can't update VA space for mapping" in the
 * kernel's log), says nothing, and the picture is black. */
#ifndef RL_IMPORT_H
#define RL_IMPORT_H
#include <libavutil/frame.h>

struct rl_import;
/* `frames` are the Vulkan pictures to make. NULL without an error in `*ret` where FFmpeg's own way is right. */
struct rl_import *rl_import_open(AVBufferRef *frames, int *ret);
void rl_import_close(struct rl_import *m);
/* `from` is a DRM picture of one plane; waits until it is written. `to` gets the Vulkan picture, which is
 * the same one whenever the compositor sends that buffer again. */
int rl_import_run(struct rl_import *m, const AVFrame *from, AVFrame *to);
#endif

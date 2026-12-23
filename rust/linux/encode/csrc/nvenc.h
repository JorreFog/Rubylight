/* A new bitrate for NVENC without a keyframe.
 * NVENC can change its rate between two pictures, but libavcodec asks it for a reset and a keyframe with every
 * change. This finds the driver's functions in libavcodec's encoder and clears those two flags on the way. */
#ifndef RL_NVENC_H
#define RL_NVENC_H
#include <stddef.h>

/* `options` is the private context, `size` bytes, of an NVENC encoder that is open. Returns 1 when its rate can now
 * change without a keyframe. Otherwise nothing is changed: an unknown driver interface or libavcodec. */
int rl_nvenc_follow(void *options, size_t size);
/* Until it is called with 0: changes of the rate that this thread causes need no keyframe. */
void rl_nvenc_keep(int keep);
#endif

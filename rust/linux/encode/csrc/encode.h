/* The C side of rubylight-linux-encode. Every struct matches one in src/ffi.rs. */
#ifndef RL_ENCODE_H
#define RL_ENCODE_H
#include <stdint.h>
#include <stddef.h>

struct rl_settings {
	const char *codec;      /* libavcodec's name of the encoder; unused by x264 */
	const char *device;     /* render node, or NULL */
	const char *preset;
	const char *options;    /* key=value:key=value for the encoder, or NULL */
	int32_t width, height, fps_num, fps_den;
	int32_t bitrate_kbps, vbv_kbits;
	int32_t slices, threads, references;
	int32_t ten_bit, yuv444, whole_frames;
	int32_t multipass, split; /* NVENC: its own numbers */
	/* ITU-T H.273 numbers */
	int32_t primaries, transfer, matrix, full_range;
	int32_t hdr;            /* the fields below are set */
	uint16_t display_primaries[3][2]; /* red, green, blue; 0.00002 */
	uint16_t white_point[2];
	uint32_t max_luminance, min_luminance; /* 0.0001 nits */
	uint16_t max_cll, max_fall;
};

struct rl_dmabuf {
	int32_t planes;
	int32_t fds[4];
	uint32_t offsets[4], strides[4];
	uint32_t fourcc, width, height;
	uint64_t modifier;
};

struct rl_plane { uint8_t *data; int32_t stride; };

/* A piece of a frame, in the order it goes on the wire. */
struct rl_piece { const uint8_t *data; size_t size; int32_t last, keyframe; };
typedef void (*rl_emit)(void *context, const struct rl_piece *piece);

struct rl_x264;
struct rl_x264 *rl_x264_open(const struct rl_settings *settings, char *error, size_t room);
void rl_x264_close(struct rl_x264 *e);
int rl_x264_planes(struct rl_x264 *e, struct rl_plane planes[3]);
int rl_x264_encode(struct rl_x264 *e, int64_t number, int keyframe, rl_emit emit, void *context);
int rl_x264_bitrate(struct rl_x264 *e, int32_t kbps, int32_t vbv_kbits);
int rl_x264_invalidate(struct rl_x264 *e, int64_t from);

struct rl_av;
/* Opens what NVENC needs to take GPU buffers from `device`, a render node or NULL, and keeps it for the
 * process: 0.3 s the first time, which the first picture would take otherwise. Nothing after that. */
int rl_av_prepare(const char *device, char *error, size_t room);
struct rl_av *rl_av_open(const struct rl_settings *settings, char *error, size_t room);
void rl_av_close(struct rl_av *e);
int rl_av_planes(struct rl_av *e, struct rl_plane planes[3], char *error, size_t room);
/* What rl_av_encode returns when this GPU cannot read the buffer */
#define RL_REFUSED (-0x7265)
int rl_av_encode(struct rl_av *e, const struct rl_dmabuf *image, int64_t number, int keyframe,
		 rl_emit emit, void *context, char *error, size_t room);
/* Whether the rate can change without a keyframe; known once the encoder has had a picture */
int rl_av_follows(const struct rl_av *e);
/* 1 when the encoder was started again and its next picture is a keyframe; `follow`: not where it can do without */
int rl_av_bitrate(struct rl_av *e, int32_t kbps, int32_t vbv_kbits, int follow, char *error, size_t room);
#endif

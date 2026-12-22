/* AC3 and E-AC3 for audio passthrough through libavcodec: one frame in, one frame out. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavutil/channel_layout.h>

#define FRAME_SAMPLES 1536

struct rl_audio { AVCodecContext *ctx; AVFrame *frame; AVPacket *packet; int64_t pts; };

static int fail(char *error, size_t room, const char *what, int code)
{
	char reason[AV_ERROR_MAX_STRING_SIZE] = "";
	av_strerror(code, reason, sizeof(reason));
	snprintf(error, room, "%s: %s", what, reason);
	return code;
}

void rl_audio_close(struct rl_audio *a)
{
	avcodec_free_context(&a->ctx);
	av_frame_free(&a->frame);
	av_packet_free(&a->packet);
	av_free(a);
}

/* bitrate 0 opens a decoder */
struct rl_audio *rl_audio_open(int eac3, int channels, int bitrate, char *error, size_t room)
{
	enum AVCodecID id = eac3 ? AV_CODEC_ID_EAC3 : AV_CODEC_ID_AC3;
	const AVCodec *codec = bitrate ? avcodec_find_encoder(id) : avcodec_find_decoder(id);
	uint64_t mask = channels == 8 ? AV_CH_LAYOUT_7POINT1 : channels == 6 ? AV_CH_LAYOUT_5POINT1_BACK : AV_CH_LAYOUT_STEREO;
	struct rl_audio *a = av_mallocz(sizeof(*a));
	int ret = AVERROR(ENOMEM);

	if (!a) return NULL;
	if (!codec) {
		snprintf(error, room, "this FFmpeg has no %s", eac3 ? "E-AC3" : "AC3");
		goto fail;
	}
	a->ctx = avcodec_alloc_context3(codec);
	a->frame = av_frame_alloc();
	a->packet = av_packet_alloc();
	if (!a->ctx || !a->frame || !a->packet) goto why;
	if (bitrate) {
		a->ctx->sample_fmt = AV_SAMPLE_FMT_FLTP;
		a->ctx->sample_rate = 48000;
		a->ctx->bit_rate = bitrate;
		ret = av_channel_layout_from_mask(&a->ctx->ch_layout, mask);
		if (ret < 0) goto why;
	}
	ret = avcodec_open2(a->ctx, codec, NULL);
	if (ret < 0) goto why;
	if (bitrate) {
		a->frame->format = AV_SAMPLE_FMT_FLTP;
		a->frame->sample_rate = 48000;
		a->frame->nb_samples = a->ctx->frame_size;
		ret = av_channel_layout_copy(&a->frame->ch_layout, &a->ctx->ch_layout);
		if (ret >= 0) ret = av_frame_get_buffer(a->frame, 0);
		if (ret < 0) goto why;
		if (a->ctx->frame_size != FRAME_SAMPLES) {
			snprintf(error, room, "FFmpeg takes %d samples per frame", a->ctx->frame_size);
			goto fail;
		}
	}
	return a;
why:
	fail(error, room, bitrate ? "opening the encoder" : "opening the decoder", ret);
fail:
	rl_audio_close(a);
	return NULL;
}

/* The bytes stay valid until the next call. */
int rl_audio_encode(struct rl_audio *a, const float *samples, const uint8_t **data, char *error, size_t room)
{
	const int channels = a->ctx->ch_layout.nb_channels;
	int ret = av_frame_make_writable(a->frame);

	if (ret < 0) return fail(error, room, "audio frame", ret);
	for (int c = 0; c < channels; c++) {
		float *plane = (float *)a->frame->extended_data[c];
		for (int i = 0; i < FRAME_SAMPLES; i++) plane[i] = samples[i * channels + c];
	}
	a->frame->pts = a->pts;
	a->pts += FRAME_SAMPLES;
	ret = avcodec_send_frame(a->ctx, a->frame);
	av_packet_unref(a->packet);
	if (ret >= 0) ret = avcodec_receive_packet(a->ctx, a->packet);
	if (ret < 0) return fail(error, room, "encoding audio", ret);
	*data = a->packet->data;
	return a->packet->size;
}

/* Samples per channel, interleaved into room for `limit` floats */
int rl_audio_decode(struct rl_audio *a, const uint8_t *data, int size, float *out, int limit, int *channels,
		    char *error, size_t room)
{
	int ret, count;

	av_packet_unref(a->packet);
	ret = av_new_packet(a->packet, size);
	if (ret >= 0) {
		memcpy(a->packet->data, data, size);
		ret = avcodec_send_packet(a->ctx, a->packet);
	}
	if (ret >= 0) ret = avcodec_receive_frame(a->ctx, a->frame);
	if (ret < 0) return fail(error, room, "decoding audio", ret);
	*channels = a->frame->ch_layout.nb_channels;
	count = a->frame->nb_samples;
	if (a->frame->format != AV_SAMPLE_FMT_FLTP || count * *channels > limit)
		return fail(error, room, "decoding audio", AVERROR_INVALIDDATA);
	for (int i = 0; i < count; i++)
		for (int c = 0; c < *channels; c++)
			out[i * *channels + c] = ((const float *)a->frame->extended_data[c])[i];
	return count;
}

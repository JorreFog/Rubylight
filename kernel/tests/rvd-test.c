// SPDX-License-Identifier: GPL-2.0-only
/*
 * Tests of the Rubylight virtual display driver. Needs root, the module loaded,
 * and no compositor running on it.
 *
 *   rvd-test [-l] [test...]
 */
#include "comp.h"

#include <sched.h>
#include <signal.h>
#include <stdarg.h>
#include <pthread.h>
#include <sys/prctl.h>
#include <linux/dma-buf.h>
#include <linux/sync_file.h>
#include <linux/udmabuf.h>

#define fail(fmt, ...) do { \
	printf("# %s:%d: " fmt "\n", __func__, __LINE__, ##__VA_ARGS__); \
	fflush(stdout); \
	_exit(1); \
} while (0)
#define CHECK(cond) do { if (!(cond)) fail("%s (errno %d)", #cond, errno); } while (0)
#define EQ(a, b) do { \
	long long a_ = (long long)(a), b_ = (long long)(b); \
	if (a_ != b_) \
		fail("%s is %lld, not %s (%lld)", #a, a_, #b, b_); \
} while (0)
#define skip(fmt, ...) do { \
	printf("# skipped: " fmt "\n", ##__VA_ARGS__); \
	fflush(stdout); \
	_exit(77); \
} while (0)
#define note(fmt, ...) do { printf("# " fmt "\n", ##__VA_ARGS__); fflush(stdout); } while (0)

static int control;

/* A plugged in display and the compositor's view of it */
struct setup {
	struct rvd_create in;
	int fd;
	struct comp c;
	struct buffer b[4];
};

static void identity(struct rvd_create *in, uint8_t id)
{
	memset(in->identity, id, sizeof(in->identity));
}

static int create(struct rvd_create *in)
{
	int ret = xioctl(control, RVD_IOC_CREATE, in);

	return ret ? ret : in->fd;
}

static void setup_flags(struct setup *s, uint32_t width, uint32_t height, uint32_t num, uint32_t den,
			uint32_t flags)
{
	struct rvd_mode m = mode(width, height, num, den);

	memset(s, 0, sizeof(*s));
	create_init(&s->in, &m, 1);
	s->in.flags = flags;
	s->fd = create(&s->in);
	CHECK(s->fd >= 0);
	EQ(comp_open(&s->c, s->in.connector_id, s->in.crtc_id), 0);
	CHECK(comp_probe(&s->c));
}

static void light(struct setup *s, uint32_t format)
{
	for (unsigned int i = 0; i < ARRAY_LEN(s->b); i++) {
		EQ(buffer_new(s->c.fd, &s->b[i], s->c.mode.hdisplay, s->c.mode.vdisplay, format), 0);
		buffer_fill(&s->b[i], i + 1);
	}
	EQ(comp_modeset(&s->c, &s->b[0]), 0);
}

static void setup_lit(struct setup *s, uint32_t width, uint32_t height, uint32_t hz)
{
	setup_flags(s, width, height, hz, 1, RVD_DISPLAY_CURSOR);
	light(s, DRM_FORMAT_XRGB8888);
}

static void teardown(struct setup *s)
{
	for (unsigned int i = 0; i < ARRAY_LEN(s->b); i++)
		if (s->c.fd >= 0 && s->b[i].map)
			buffer_free(s->c.fd, &s->b[i]);
	comp_close(&s->c);
	if (s->fd >= 0)
		close(s->fd);
}

static int acquire(int fd, uint32_t flags, struct rvd_acquire *a)
{
	memset(a, 0, sizeof(*a));
	a->flags = flags;
	return xioctl(fd, RVD_IOC_ACQUIRE, a);
}

static int release(int fd, uint64_t frame, uint32_t *status)
{
	struct rvd_release r = { .frame_id = frame, .fence_fd = -1 };
	int ret = xioctl(fd, RVD_IOC_RELEASE, &r);

	if (status)
		*status = r.status;
	return ret;
}

static void close_fds(struct rvd_acquire *a)
{
	for (int i = 0; i < 4; i++)
		if (a->fds[i] >= 0)
			close(a->fds[i]);
	if (a->fence_fd >= 0)
		close(a->fence_fd);
}

static struct rvd_state state(int fd)
{
	struct rvd_state st = {};

	EQ(xioctl(fd, RVD_IOC_STATE, &st), 0);
	return st;
}

static struct rvd_stats stats(int fd)
{
	struct rvd_stats st = {};

	EQ(xioctl(fd, RVD_IOC_STATS, &st), 0);
	return st;
}

static struct rvd_info driver_info(void)
{
	struct rvd_info info = {};

	EQ(xioctl(control, RVD_IOC_INFO, &info), 0);
	return info;
}

static uint32_t display_count(void)
{
	struct rvd_list list = { .entry_size = sizeof(struct rvd_list_entry) };

	EQ(xioctl(control, RVD_IOC_LIST, &list), 0);
	return list.count;
}

/* The next frame has this picture. */
static void expect_picture(int fd, const struct buffer *b, uint32_t seed)
{
	struct rvd_acquire a;
	uint8_t *map;
	uint64_t size;

	CHECK(wait_fd(fd, POLLIN, 1000) & POLLIN);
	EQ(acquire(fd, RVD_ACQUIRE_EXPORT, &a), 0);
	EQ(a.width, b->width);
	EQ(a.height, b->height);
	EQ(a.fourcc, b->format);
	EQ(a.num_planes, 1);
	EQ(a.pitches[0], b->pitch);
	EQ(a.modifier, DRM_FORMAT_MOD_LINEAR);
	size = (uint64_t)a.pitches[0] * a.height;
	map = mmap(NULL, a.offsets[0] + size, PROT_READ, MAP_SHARED, a.fds[0], 0);
	CHECK(map != MAP_FAILED);
	for (uint64_t i = 0; i < size; i++)
		if (map[a.offsets[0] + i] != pattern(seed, i))
			fail("byte %llu is wrong", (unsigned long long)i);
	munmap(map, a.offsets[0] + size);
	/* The consumer cannot write into the compositor's picture. */
	CHECK(mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, a.fds[0], 0) == MAP_FAILED);
	EQ(release(fd, a.frame_id, NULL), 0);
	close_fds(&a);
}

/* Interface */

static void t_info(void)
{
	struct rvd_info info = {};

	EQ(xioctl(control, RVD_IOC_INFO, &info), 0);
	EQ(info.abi_major, RVD_ABI_MAJOR);
	EQ(info.max_displays, 16);
	EQ(info.max_refresh_mhz, 1000000);
	CHECK(info.features & RVD_FEATURE_FRAMES);
	EQ(info.drm_major, 226);
	EQ(display_count(), 0);
}

static void t_create_destroy(void)
{
	struct rvd_mode modes[2] = { mode(1920, 1080, 60000, 1001), mode(1280, 720, 120, 1) };
	struct rvd_create in;
	uint64_t generation;
	struct comp c;
	int fd;

	modes[1].flags = RVD_MODE_PREFERRED;
	create_init(&in, modes, 2);
	in.width_mm = 600;
	in.height_mm = 340;
	in.flags |= RVD_DISPLAY_VRR;
	fd = create(&in);
	CHECK(fd >= 0);
	EQ(display_count(), 1);
	EQ(comp_open(&c, in.connector_id, in.crtc_id), 0);
	CHECK(comp_probe(&c));
	EQ(c.mode.hdisplay, 1280);
	EQ(c.mode.vrefresh, 120);
	EQ(prop_value(c.fd, in.connector_id, DRM_MODE_OBJECT_CONNECTOR, "vrr_capable"), 1);
	generation = in.generation;
	EQ(xioctl(fd, RVD_IOC_DESTROY, NULL), 0);
	EQ(xioctl(fd, RVD_IOC_DESTROY, NULL), -ENODEV);
	CHECK(wait_fd(fd, POLLIN, 0) & POLLHUP);
	EQ(display_count(), 0);
	CHECK(!comp_probe(&c));
	close(fd);
	fd = create(&in);
	CHECK(fd >= 0);
	CHECK(in.generation > generation);
	close(fd);
	comp_close(&c);
}

/* The compositor reads the very EDID the client's display was given. */
static void t_edid(void)
{
	/* 1.4, digital, 10 bit DisplayPort, 1920x1080 at 60 Hz */
	uint8_t edid[128] = {
		0, 255, 255, 255, 255, 255, 255, 0, 0x4a, 0x4c, 1, 0, 1, 0, 0, 0,
		1, 36, 1, 4, 0xb5, 60, 34, 120, 0x22, 0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26,
		0x0f, 0x50, 0x54, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
		0x02, 0x3a, 0x80, 0x18, 0x71, 0x38, 0x2d, 0x40, 0x58, 0x2c, 0x45, 0, 0x58, 0x54,
		0x21, 0, 0, 0x1e, 0, 0, 0, 0xfc, 0, 'T', 'e', 's', 't', 10, 32, 32, 32, 32, 32, 32,
		32, 32,
	};
	struct rvd_mode m = mode(1920, 1080, 60, 1);
	drmModePropertyBlobPtr blob;
	struct rvd_create in;
	uint8_t sum = 0;
	struct comp c;
	uint64_t id;
	int fd;

	for (int i = 0; i < 127; i++)
		sum += edid[i];
	edid[127] = -sum;
	for (int i = 0; i < 2; i++) {
		create_init(&in, &m, 1);
		in.edid_ptr = PTR(edid);
		in.edid_len = i ? 0 : sizeof(edid);
		if (i)
			in.edid_ptr = 0;
		fd = create(&in);
		CHECK(fd >= 0);
		EQ(comp_open(&c, in.connector_id, in.crtc_id), 0);
		CHECK(comp_probe(&c));
		id = prop_value(c.fd, in.connector_id, DRM_MODE_OBJECT_CONNECTOR, "EDID");
		if (!i) {
			blob = drmModeGetPropertyBlob(c.fd, id);
			CHECK(blob);
			EQ(blob->length, 128);
			EQ(memcmp(blob->data, edid, 128), 0);
			drmModeFreePropertyBlob(blob);
		} else {
			EQ(id, 0);
		}
		close(fd);
		comp_close(&c);
	}
}

static void t_invalid(void)
{
	struct rvd_mode good = mode(1920, 1080, 60, 1), bad;
	struct rvd_create in;
	struct setup s;
	struct rvd_acquire a;

#define BAD(change, err) do { create_init(&in, &good, 1); change; EQ(create(&in), err); } while (0)
	BAD(in.mode_count = 0, -EINVAL);
	BAD(in.mode_count = 65, -EINVAL);
	BAD(in.mode_count = UINT32_MAX, -EINVAL);
	BAD(in.modes_ptr = 0, -EFAULT);
	BAD(in.modes_ptr = UINT64_MAX - 8, -EFAULT);
	BAD(in.flags = 0x80, -EINVAL);
	BAD(in.create_flags = 4, -EINVAL);
	BAD(in.create_flags = RVD_CREATE_EXACT_SLOT, -EINVAL);
	BAD(in.slot = 17, -EINVAL);
	BAD(in.pad = 1, -EINVAL);
	BAD(in.reserved[3] = 1, -EINVAL);
	BAD(in.grace_ms = 600001, -EINVAL);
	BAD(in.hold_vblanks = 5, -EINVAL);
	BAD(in.vrr_min_mhz = 999, -EINVAL);
	BAD(in.max_bpc = 7, -EINVAL);
	BAD(in.width_mm = 65536, -EINVAL);
	BAD(memset(in.name, 'x', sizeof(in.name)), -EINVAL);
	BAD(in.edid_len = 128, -EFAULT);
	BAD(in.edid_len = 100; in.edid_ptr = PTR(&good), -EINVAL);
	{
		uint8_t junk[128] = { 1 };

		BAD(in.edid_len = 128; in.edid_ptr = PTR(junk), -EINVAL);
	}
#define BAD_MODE(w, h, n, d) do { bad = mode(w, h, n, d); create_init(&in, &bad, 1); \
				  EQ(create(&in), -EINVAL); } while (0)
	BAD_MODE(0, 1080, 60, 1);
	BAD_MODE(16385, 1080, 60, 1);
	BAD_MODE(1920, 15, 60, 1);
	BAD_MODE(1920, 1080, 0, 1);
	BAD_MODE(1920, 1080, 60, 0);
	BAD_MODE(1920, 1080, 1001, 1);
	BAD_MODE(1920, 1080, 999, 1000);
	BAD_MODE(1920, 1080, UINT32_MAX, 1);

	/* ioctl numbers */
	EQ(xioctl(control, RVD_IOC_ACQUIRE, &a), -ENOTTY);
	EQ(xioctl(control, _IO(RVD_IOC_MAGIC, 0xff), NULL), -ENOTTY);
	EQ(xioctl(control, _IO('x', 0), NULL), -ENOTTY);
	EQ(xioctl(control, _IOC(_IOC_READ, RVD_IOC_MAGIC, 0, 8), &a), -EINVAL);
	EQ(xioctl(control, RVD_IOC_INFO, (void *)8), -EFAULT);

	/* A newer, longer structure: fine while its new end is zero */
	{
		struct { struct rvd_info info; uint64_t more[4]; } longer;

		memset(&longer, 0xff, sizeof(longer));
		EQ(xioctl(control, _IOR(RVD_IOC_MAGIC, 0, longer), &longer), 0);
		EQ(longer.info.abi_major, RVD_ABI_MAJOR);
		EQ(longer.more[0], 0);
		EQ(longer.more[3], 0);
	}
	{
		struct { struct rvd_create in; uint64_t more; } longer = {};

		create_init(&longer.in, &good, 1);
		longer.more = 1;
		EQ(xioctl(control, _IOWR(RVD_IOC_MAGIC, 1, longer), &longer), -E2BIG);
		longer.more = 0;
		EQ(xioctl(control, _IOWR(RVD_IOC_MAGIC, 1, longer), &longer), 0);
		close(longer.in.fd);
	}

	setup_lit(&s, 640, 480, 60);
	EQ(acquire(s.fd, 4, &a), -EINVAL);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(acquire(s.fd, 0, &a), -EAGAIN);
	EQ(release(s.fd, 12345, NULL), -ENOENT);
	{
		struct rvd_release r = { .frame_id = 1, .fence_fd = s.fd };

		EQ(xioctl(s.fd, RVD_IOC_RELEASE, &r), -EINVAL);
		r.fence_fd = 9999;
		EQ(xioctl(s.fd, RVD_IOC_RELEASE, &r), -EINVAL);
	}
	{
		struct rvd_configure cfg = { .mask = 0x100 };

		EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), -EINVAL);
		cfg = (struct rvd_configure){ .mask = RVD_CONFIGURE_MODES };
		EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), -EINVAL);
	}
	{
		struct rvd_phase p = { .flags = RVD_PHASE_SHIFT };

		EQ(xioctl(s.fd, RVD_IOC_PHASE, &p), -EINVAL);
		p = (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_RATE, .rate_ppb = 5000001 };
		EQ(xioctl(s.fd, RVD_IOC_PHASE, &p), -EINVAL);
		p = (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_ANCHOR,
					.anchor_ns = UINT64_MAX };
		EQ(xioctl(s.fd, RVD_IOC_PHASE, &p), -EINVAL);
	}
	teardown(&s);
}

/* A bad output pointer must not leave a display behind. */
static void t_create_fault(void)
{
	struct rvd_mode m = mode(640, 480, 60, 1);
	struct rvd_create *in;

	in = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	create_init(in, &m, 1);
	mprotect(in, 4096, PROT_READ);
	EQ(xioctl(control, RVD_IOC_CREATE, in), -EFAULT);
	sleep_ms(50);
	EQ(display_count(), 0);
}

/* Frames */

static void t_frame(void)
{
	struct rvd_acquire a, b;
	struct rvd_state st;
	struct setup s;
	uint32_t status;

	setup_flags(&s, 1280, 720, 60, 1, RVD_DISPLAY_CURSOR);
	EQ(acquire(s.fd, 0, &a), -EAGAIN);
	EQ(state(s.fd).flags, 0);
	light(&s, DRM_FORMAT_XRGB8888);
	expect_picture(s.fd, &s.b[0], 1);
	st = state(s.fd);
	EQ(st.flags, RVD_STATE_ACTIVE);
	EQ(st.mode_width, 1280);
	EQ(st.refresh_num, 60);
	CHECK(st.on_ns && st.on_ns <= st.hotplug_ns && st.hotplug_ns <= st.probe_ns &&
	      st.probe_ns <= st.modeset_ns && st.modeset_ns <= st.first_frame_ns &&
	      st.first_frame_ns <= st.first_acquire_ns);

	/* The same frame again only on request, with the same buffer */
	EQ(acquire(s.fd, 0, &a), -EAGAIN);
	EQ(acquire(s.fd, RVD_ACQUIRE_REPEAT, &a), 0);
	CHECK(a.frame_flags & RVD_FRAME_REPEATED);
	EQ(release(s.fd, a.frame_id, &status), 0);
	EQ(status, 0);

	for (int i = 1; i < 12; i++) {
		EQ(comp_flip(&s.c, s.b[i % 3].fb), 0);
		EQ(acquire(s.fd, 0, &b), 0);
		EQ(b.frame_id, a.frame_id + i);
		EQ(b.dropped, 0);
		CHECK(!(b.frame_flags & RVD_FRAME_MODESET));
		CHECK(b.publish_ns >= b.commit_ns && b.publish_ns < b.commit_ns + 100000000);
		EQ(release(s.fd, b.frame_id, NULL), 0);
		if (i == 3)
			EQ(b.buffer_id, a.buffer_id);
		CHECK(comp_wait_flip(&s.c, 1000));
	}
	EQ(comp_flip(&s.c, s.b[3].fb), 0);
	expect_picture(s.fd, &s.b[3], 4);
	teardown(&s);
}

/* Rows an AMD GPU can import, whatever the width */
static void t_dumb_pitch(void)
{
	static const uint32_t widths[] = { 1, 2190, 2448, 3120, 3440, 3840 };
	int fd = open_card();

	CHECK(fd >= 0);
	for (unsigned int i = 0; i < ARRAY_LEN(widths); i++) {
		struct buffer b;

		EQ(buffer_new(fd, &b, widths[i], 64, DRM_FORMAT_XRGB8888), 0);
		EQ(b.pitch % 256, 0);
		CHECK(b.pitch >= widths[i] * 4 && b.size >= (uint64_t)b.pitch * 64);
		buffer_fill(&b, i);
		buffer_free(fd, &b);
	}
	close(fd);
}

static void t_formats(void)
{
	static const uint32_t formats[] = {
		DRM_FORMAT_XRGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB2101010,
		DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB16161616F, DRM_FORMAT_XBGR16161616F,
		DRM_FORMAT_XBGR16161616, DRM_FORMAT_RGB565,
	};
	struct setup s;

	setup_flags(&s, 640, 480, 240, 1, RVD_DISPLAY_CURSOR);
	for (unsigned int i = 0; i < ARRAY_LEN(formats); i++) {
		struct buffer b;

		EQ(buffer_new(s.c.fd, &b, 640, 480, formats[i]), 0);
		buffer_fill(&b, 100 + i);
		EQ(comp_modeset(&s.c, &b), 0);
		expect_picture(s.fd, &b, 100 + i);
		buffer_free(s.c.fd, &b);
	}
	teardown(&s);
}

/* The compositor never waits for a consumer that takes nothing. */
static void t_newest_wins(void)
{
	struct rvd_acquire a;
	struct rvd_stats st;
	struct setup s;
	uint64_t start;

	setup_lit(&s, 640, 480, 240);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	start = now_ns();
	for (int i = 1; i <= 24; i++) {
		EQ(comp_flip(&s.c, s.b[i % 4].fb), 0);
		CHECK(comp_wait_flip(&s.c, 1000));
	}
	CHECK(now_ns() - start < 5000000000);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.dropped, 23);
	st = stats(s.fd);
	EQ(st.frames, 25);
	EQ(st.acquired, 2);
	EQ(st.dropped, 23);
	EQ(st.held_vblanks, 0);
	teardown(&s);
}

static struct rvd_phase phase(int fd, struct rvd_phase p)
{
	EQ(xioctl(fd, RVD_IOC_PHASE, &p), 0);
	return p;
}

static void t_overrun(void)
{
	struct rvd_configure cfg = { .mask = RVD_CONFIGURE_HOLD, .hold_vblanks = 3 };
	struct rvd_acquire a, held[8];
	struct setup s;
	uint32_t status, vblank;
	int in_time = 0;

	setup_lit(&s, 640, 480, 100);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	/* Still on the screen: whole */
	CHECK(comp_wait_flip(&s.c, 1000));
	/* Given back now */
	EQ(release(s.fd, a.frame_id, &status), 0);
	EQ(status, RVD_RELEASE_OVERRUN);
	EQ(stats(s.fd).overruns, 1);

	/* A held buffer delays its flip by three vblanks, no more. */
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	vblank = s.c.vblank;
	EQ(comp_flip(&s.c, s.b[2].fb), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	CHECK(s.c.vblank - vblank >= 4);
	EQ(stats(s.fd).held_vblanks, 3);
	EQ(release(s.fd, a.frame_id, &status), 0);
	EQ(status, RVD_RELEASE_OVERRUN);

	/* Released in time: no overrun, and a delay only for vblanks that came before the release */
	for (int i = 0; i < 5; i++) {
		uint64_t before = stats(s.fd).held_vblanks;
		uint64_t vblanks = phase(s.fd, (struct rvd_phase){}).vblank_count;

		EQ(acquire(s.fd, 0, &a), 0);
		EQ(comp_flip(&s.c, s.b[i % 2].fb), 0);
		EQ(release(s.fd, a.frame_id, &status), 0);
		vblanks = phase(s.fd, (struct rvd_phase){}).vblank_count - vblanks;
		if (vblanks <= 3)
			EQ(status, 0);
		CHECK(comp_wait_flip(&s.c, 1000));
		CHECK(stats(s.fd).held_vblanks - before <= vblanks);
		in_time += !vblanks;
	}
	note("released before the next vblank in %d of 5 rounds", in_time);

	for (int i = 0; i < 8; i++)
		EQ(acquire(s.fd, RVD_ACQUIRE_REPEAT, &held[i]), 0);
	EQ(acquire(s.fd, RVD_ACQUIRE_REPEAT, &a), -EBUSY);
	EQ(stats(s.fd).held_now, 8);
	for (int i = 0; i < 8; i++)
		EQ(release(s.fd, held[i].frame_id, NULL), 0);
	EQ(release(s.fd, held[0].frame_id, NULL), -ENOENT);
	teardown(&s);
}

static int flip_damage(struct setup *s, const struct buffer *b, const struct drm_mode_rect *rects,
		       uint32_t count)
{
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	uint32_t blob = 0;
	int ret;

	plane_add(&s->c, req, s->c.primary, "FB_ID", b->fb);
	if (count)
		drmModeCreatePropertyBlob(s->c.fd, rects, count * sizeof(*rects), &blob);
	plane_add(&s->c, req, s->c.primary, "FB_DAMAGE_CLIPS", blob);
	ret = commit(&s->c, req, 0);
	drmModeAtomicFree(req);
	if (blob)
		drmModeDestroyPropertyBlob(s->c.fd, blob);
	return ret;
}

static void t_damage(void)
{
	struct drm_mode_rect r1 = { 10, 20, 30, 40 }, r2 = { 100, 100, 200, 110 }, many[20];
	struct rvd_acquire a;
	struct setup s;

	setup_lit(&s, 640, 480, 240);
	EQ(acquire(s.fd, 0, &a), 0);
	CHECK(a.frame_flags & RVD_FRAME_FULL_DAMAGE);
	CHECK(a.frame_flags & RVD_FRAME_MODESET);
	release(s.fd, a.frame_id, NULL);

	EQ(flip_damage(&s, &s.b[1], &r1, 1), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.frame_flags & RVD_FRAME_FULL_DAMAGE, 0);
	EQ(a.damage_count, 1);
	EQ(a.damage[0].x1, 10);
	EQ(a.damage[0].y2, 40);
	release(s.fd, a.frame_id, NULL);

	/* Damage of a frame nobody took adds up. */
	EQ(flip_damage(&s, &s.b[0], &r1, 1), 0);
	EQ(flip_damage(&s, &s.b[1], &r2, 1), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.dropped, 1);
	EQ(a.damage_count, 2);
	release(s.fd, a.frame_id, NULL);

	for (int i = 0; i < 20; i++)
		many[i] = (struct drm_mode_rect){ i * 20, i * 10, i * 20 + 5, i * 10 + 5 };
	EQ(flip_damage(&s, &s.b[0], many, 20), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.damage_count, 16);
	EQ(a.damage[15].x1, 300);
	EQ(a.damage[15].x2, 385);
	release(s.fd, a.frame_id, NULL);

	/* No damage information: everything */
	EQ(flip_damage(&s, &s.b[1], NULL, 0), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.damage_count, 1);
	EQ(a.damage[0].x2, 640);
	EQ(a.damage[0].y2, 480);
	release(s.fd, a.frame_id, NULL);

	/* Drawing into the buffer on the screen makes a frame, and tells who holds it. */
	EQ(acquire(s.fd, RVD_ACQUIRE_REPEAT, &a), 0);
	{
		uint32_t status;

		EQ(flip_damage(&s, &s.b[1], &r1, 1), 0);
		EQ(release(s.fd, a.frame_id, &status), 0);
		EQ(status, RVD_RELEASE_OVERRUN);
		EQ(acquire(s.fd, 0, &a), 0);
		EQ(a.damage_count, 1);
		EQ(release(s.fd, a.frame_id, &status), 0);
		EQ(status, 0);
	}
	teardown(&s);
}

/* Cursor */

static int cursor_commit(struct setup *s, const struct buffer *b, int x, int y, uint32_t flags)
{
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	int ret;

	plane_set(&s->c, req, s->c.cursor, b ? b->fb : 0, 0, 0, b ? b->width : 0, b ? b->height : 0,
		  x, y, b ? b->width : 0, b ? b->height : 0);
	ret = commit(&s->c, req, flags);
	drmModeAtomicFree(req);
	return ret;
}

static void t_cursor(void)
{
	uint8_t *image = malloc(256 * 256 * 4);
	struct rvd_configure cfg = { .mask = RVD_CONFIGURE_FLAGS, .flags = 0 };
	struct rvd_cursor cur = {};
	struct rvd_acquire a;
	struct buffer b[3];
	struct setup s;
	uint64_t serial, known;

	setup_lit(&s, 640, 480, 240);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.visible, 0);
	state(s.fd);
	EQ(wait_fd(s.fd, POLLPRI, 0), 0);
	for (int i = 0; i < 2; i++) {
		EQ(buffer_new(s.c.fd, &b[i], 64, 64, DRM_FORMAT_ARGB8888), 0);
		buffer_fill(&b[i], 50 + i);
	}
	EQ(cursor_commit(&s, &b[0], 100, 200, 0), 0);
	CHECK(wait_fd(s.fd, POLLPRI, 100) & POLLPRI);
	cur = (struct rvd_cursor){ .image_ptr = PTR(image), .image_len = 256 * 256 * 4 };
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.visible, 1);
	EQ(cur.x, 100);
	EQ(cur.y, 200);
	EQ(cur.width, 64);
	EQ(cur.pitch, 256);
	EQ(cur.image_len, 64 * 64 * 4);
	for (int i = 0; i < 64 * 64 * 4; i++)
		EQ(image[i], pattern(50, i));
	EQ(wait_fd(s.fd, POLLPRI, 0), 0);
	known = cur.image_serial;
	serial = cur.serial;

	/* A move is no new picture and no new image. */
	EQ(cursor_commit(&s, &b[0], -10, 5, 0), 0);
	EQ(acquire(s.fd, 0, &a), -EAGAIN);
	cur = (struct rvd_cursor){ .known_image = known, .image_ptr = PTR(image), .image_len = 1 << 18 };
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.x, -10);
	EQ(cur.image_len, 0);
	EQ(cur.image_serial, known);
	CHECK(cur.serial > serial);

	/* The same image in another buffer is the same image. */
	EQ(buffer_new(s.c.fd, &b[2], 64, 64, DRM_FORMAT_ARGB8888), 0);
	buffer_fill(&b[2], 50);
	EQ(cursor_commit(&s, &b[2], -10, 5, 0), 0);
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.image_serial, known);
	EQ(cursor_commit(&s, &b[1], -10, 5, 0), 0);
	cur = (struct rvd_cursor){ .known_image = known };
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	CHECK(cur.image_serial != known);
	EQ(cur.image_len, 0);

	/* Room too small: nothing is written, the size is known. */
	cur = (struct rvd_cursor){ .image_ptr = PTR(image), .image_len = 100 };
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.image_len, 0);
	EQ(cur.width, 64);
	cur = (struct rvd_cursor){ .image_ptr = 8, .image_len = 1 << 18 };
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), -EFAULT);

	EQ(cursor_commit(&s, NULL, 0, 0, 0), 0);
	cur = (struct rvd_cursor){};
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.visible, 0);

	/* A consumer that does not draw cursors: the compositor has to. */
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	EQ(cursor_commit(&s, &b[1], 0, 0, DRM_MODE_ATOMIC_TEST_ONLY), -EINVAL);

	/* A cursor it showed before does not keep the output from changing. */
	cfg.flags = RVD_DISPLAY_CURSOR;
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	EQ(cursor_commit(&s, &b[1], 0, 0, 0), 0);
	cfg.flags = 0;
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	EQ(cursor_commit(&s, &b[1], 1, 0, 0), -EINVAL);
	EQ(comp_off(&s.c), 0);
	EQ(comp_modeset(&s.c, &s.b[0]), 0);

	/* Too large */
	buffer_free(s.c.fd, &b[2]);
	EQ(buffer_new(s.c.fd, &b[2], 512, 64, DRM_FORMAT_ARGB8888), 0);
	cfg.flags = RVD_DISPLAY_CURSOR;
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	CHECK(cursor_commit(&s, &b[2], 0, 0, DRM_MODE_ATOMIC_TEST_ONLY) < 0);

	/* The legacy ioctls */
	EQ(drmModeSetCursor(s.c.fd, s.c.crtc, b[1].handle, 64, 64), 0);
	EQ(drmModeMoveCursor(s.c.fd, s.c.crtc, 33, 44), 0);
	EQ(xioctl(s.fd, RVD_IOC_CURSOR, &cur), 0);
	EQ(cur.visible, 1);
	EQ(cur.x, 33);
	EQ(cur.y, 44);
	for (int i = 0; i < 3; i++)
		buffer_free(s.c.fd, &b[i]);
	teardown(&s);
}

/* Colour */

static int hdr_commit(struct setup *s, const struct buffer *b, uint32_t eotf, uint32_t colorspace,
		      uint32_t flags)
{
	struct hdr_output_metadata meta = {
		.metadata_type = 0,
		.hdmi_metadata_type1 = {
			.eotf = eotf,
			.display_primaries = { { 35400, 14600 }, { 8500, 39850 }, { 6550, 2300 } },
			.white_point = { 15635, 16450 },
			.max_display_mastering_luminance = 1000,
			.min_display_mastering_luminance = 50,
			.max_cll = 900,
			.max_fall = 400,
		},
	};
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	uint32_t blob;
	int ret;

	drmModeCreatePropertyBlob(s->c.fd, &meta, sizeof(meta), &blob);
	conn_add(&s->c, req, "HDR_OUTPUT_METADATA", eotf ? blob : 0);
	conn_add(&s->c, req, "Colorspace", colorspace);
	conn_add(&s->c, req, "max bpc", 10);
	plane_add(&s->c, req, s->c.primary, "FB_ID", b->fb);
	ret = commit(&s->c, req, flags);
	drmModeAtomicFree(req);
	return ret;
}

static void t_hdr(void)
{
	struct rvd_acquire a;
	struct rvd_state st;
	struct buffer deep;
	struct setup s;

	setup_flags(&s, 1280, 720, 60, 1, RVD_DISPLAY_CURSOR);
	light(&s, DRM_FORMAT_XRGB8888);
	EQ(hdr_commit(&s, &s.b[1], 2, 9, DRM_MODE_ATOMIC_TEST_ONLY | DRM_MODE_ATOMIC_ALLOW_MODESET),
	   -EINVAL);
	teardown(&s);

	setup_flags(&s, 1280, 720, 60, 1, RVD_DISPLAY_CURSOR | RVD_DISPLAY_HDR);
	light(&s, DRM_FORMAT_XRGB8888);
	EQ(buffer_new(s.c.fd, &deep, 1280, 720, DRM_FORMAT_XBGR2101010), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.hdr.valid, 0);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	state(s.fd);
	EQ(hdr_commit(&s, &deep, 2, 9 /* BT2020_RGB */, DRM_MODE_ATOMIC_ALLOW_MODESET), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.fourcc, DRM_FORMAT_XBGR2101010);
	EQ(a.hdr.valid, 1);
	EQ(a.hdr.eotf, 2);
	EQ(a.hdr.primaries[0][0], 35400);
	EQ(a.hdr.primaries[2][1], 2300);
	EQ(a.hdr.white_point[1], 16450);
	EQ(a.hdr.max_mastering_luminance, 1000);
	EQ(a.hdr.min_mastering_luminance, 50);
	EQ(a.hdr.max_cll, 900);
	EQ(a.hdr.max_fall, 400);
	EQ(a.colorspace, 9);
	EQ(a.max_bpc, 10);
	CHECK(wait_fd(s.fd, POLLPRI, 0) & POLLPRI);
	st = state(s.fd);
	EQ(st.hdr.eotf, 2);
	EQ(st.colorspace, 9);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	EQ(hdr_commit(&s, &s.b[2], 0, 0, DRM_MODE_ATOMIC_ALLOW_MODESET), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.hdr.valid, 0);
	EQ(a.colorspace, 0);
	/* Metadata alone makes a frame as well. */
	EQ(hdr_commit(&s, &s.b[2], 3, 9, DRM_MODE_ATOMIC_ALLOW_MODESET), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.hdr.eotf, 3);
	buffer_free(s.c.fd, &deep);
	teardown(&s);
}

static void t_color(void)
{
	struct drm_color_ctm ctm = { .matrix = { 1ULL << 32, 1ULL << 63 | 5, 0, 0, 1ULL << 31 } };
	struct drm_color_lut lut[1024];
	struct rvd_color_lut got[1024];
	struct rvd_configure cfg = { .mask = RVD_CONFIGURE_FLAGS, .flags = RVD_DISPLAY_COLOR };
	struct rvd_color color = { .gamma_ptr = PTR(got), .gamma_len = 1024 };
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	uint32_t blob_lut, blob_ctm;
	struct rvd_acquire a;
	struct setup s;

	for (int i = 0; i < 1024; i++)
		lut[i] = (struct drm_color_lut){ .red = i, .green = 2 * i, .blue = 65535 - i };
	setup_lit(&s, 640, 480, 240);
	EQ(acquire(s.fd, 0, &a), 0);
	drmModeCreatePropertyBlob(s.c.fd, lut, sizeof(lut), &blob_lut);
	drmModeCreatePropertyBlob(s.c.fd, &ctm, sizeof(ctm), &blob_ctm);
	crtc_add(&s.c, req, "GAMMA_LUT", blob_lut);
	crtc_add(&s.c, req, "CTM", blob_ctm);
	EQ(commit(&s.c, req, DRM_MODE_ATOMIC_TEST_ONLY), -EINVAL);
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	EQ(commit(&s.c, req, 0), 0);
	/* The same buffer looks different now, so that is a frame. */
	{
		struct rvd_acquire b;

		EQ(acquire(s.fd, 0, &b), 0);
		CHECK(b.color_serial > a.color_serial);
	}
	EQ(xioctl(s.fd, RVD_IOC_COLOR, &color), 0);
	EQ(color.gamma_len, 1024);
	EQ(color.degamma_len, 0);
	EQ(color.ctm_valid, 1);
	EQ(color.ctm[1], 1ULL << 63 | 5);
	EQ(memcmp(got, lut, sizeof(lut)), 0);
	drmModeAtomicFree(req);
	teardown(&s);
}

static void t_transform(void)
{
	struct rvd_configure cfg = { .mask = RVD_CONFIGURE_FLAGS, .flags = RVD_DISPLAY_TRANSFORM };
	drmModeAtomicReqPtr req;
	struct rvd_acquire a;
	struct buffer big;
	struct setup s;

	setup_lit(&s, 640, 480, 240);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(buffer_new(s.c.fd, &big, 1920, 1080, DRM_FORMAT_XRGB8888), 0);

	/* A crop is part of the offset. */
	req = drmModeAtomicAlloc();
	plane_set(&s.c, req, s.c.primary, big.fb, 100, 50, 640, 480, 0, 0, 640, 480);
	EQ(commit(&s.c, req, 0), 0);
	drmModeAtomicFree(req);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.offsets[0], 50 * big.pitch + 400);
	EQ(a.width, 640);
	EQ(a.src_x, 0);
	EQ(a.src_w, 640 << 16);
	EQ(a.damage[0].x1, 0);
	EQ(a.damage[0].x2, 640);

	/* Scaling and rotation only when the consumer does them */
	req = drmModeAtomicAlloc();
	plane_set(&s.c, req, s.c.primary, big.fb, 0, 0, 1920, 1080, 20, 10, 600, 460);
	plane_add(&s.c, req, s.c.primary, "rotation", DRM_MODE_ROTATE_180);
	CHECK(commit(&s.c, req, DRM_MODE_ATOMIC_TEST_ONLY) < 0);
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	EQ(commit(&s.c, req, 0), 0);
	drmModeAtomicFree(req);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.width, 1920);
	EQ(a.src_w, 1920 << 16);
	EQ(a.dst_x, 20);
	EQ(a.dst_w, 600);
	EQ(a.dst_h, 460);
	EQ(a.rotation, DRM_MODE_ROTATE_180);
	buffer_free(s.c.fd, &big);
	teardown(&s);
}

/* Turning on and off */

static void t_uevents(void)
{
	int uevents = uevent_open();
	struct setup s;

	CHECK(uevents >= 0);
	setup_flags(&s, 640, 480, 60, 1, 0);
	CHECK(uevent_hotplug(uevents, s.in.connector_id, 1000));
	EQ(uevent_hotplug(uevents, 0, 50), 0);	/* exactly one */
	close(s.fd);
	CHECK(uevent_hotplug(uevents, s.in.connector_id, 1000));
	EQ(uevent_hotplug(uevents, 0, 50), 0);
	s.fd = -1;
	teardown(&s);
}

/* The compositor never takes a new client's monitor for the last client's. */
static void t_identity(void)
{
	struct rvd_mode big = mode(1920, 1080, 60, 1), small = mode(800, 600, 60, 1);
	int uevents = uevent_open(), fd, other;
	struct rvd_acquire a;
	struct rvd_create in;
	struct buffer b, b2;
	struct comp c;
	uint32_t slot;

	create_init(&in, &big, 1);
	identity(&in, 1);
	fd = create(&in);
	CHECK(fd >= 0);
	slot = in.assigned_slot;
	EQ(comp_open(&c, in.connector_id, in.crtc_id), 0);
	CHECK(comp_probe(&c));
	EQ(buffer_new(c.fd, &b, 1920, 1080, DRM_FORMAT_XRGB8888), 0);
	EQ(comp_modeset(&c, &b), 0);

	/* Off and on, same client: same connector, still lit, a frame at once */
	close(fd);
	fd = create(&in);
	CHECK(fd >= 0);
	EQ(in.assigned_slot, slot);
	EQ(in.reattached, 0);
	EQ(acquire(fd, 0, &a), 0);
	CHECK(a.frame_flags & RVD_FRAME_FULL_DAMAGE);
	CHECK(comp_probe(&c));
	close(fd);

	/* Another client is put elsewhere while the last one's output is lit... */
	create_init(&in, &small, 1);
	identity(&in, 2);
	other = create(&in);
	CHECK(other >= 0);
	CHECK(in.assigned_slot != slot);
	close(other);

	/* ...and when it insists on the slot, the compositor sees the monitor go first. */
	in.slot = slot;
	in.create_flags = RVD_CREATE_EXACT_SLOT;
	other = create(&in);
	CHECK(other >= 0);
	EQ(acquire(other, RVD_ACQUIRE_REPEAT, &a), -EAGAIN);
	EQ(state(other).flags, 0);
	while (uevent_hotplug(uevents, 0, 50))
		;
	CHECK(!comp_probe(&c));
	CHECK(uevent_hotplug(uevents, in.connector_id, 1000));
	EQ(acquire(other, RVD_ACQUIRE_REPEAT, &a), -EAGAIN);
	CHECK(comp_probe(&c));
	EQ(c.mode.hdisplay, 800);
	EQ(comp_off(&c), 0);
	EQ(buffer_new(c.fd, &b2, 800, 600, DRM_FORMAT_XRGB8888), 0);
	EQ(comp_modeset(&c, &b2), 0);
	EQ(acquire(other, 0, &a), 0);
	EQ(a.width, 800);
	EQ(a.dropped, 0);

	/* The same client with other modes: noticed as well */
	close(other);
	in.modes_ptr = PTR(&big);
	other = create(&in);
	CHECK(other >= 0);
	CHECK(!comp_probe(&c));
	CHECK(comp_probe(&c));
	EQ(c.mode.hdisplay, 1920);
	close(other);
	comp_close(&c);
}

static void t_grace(void)
{
	struct rvd_mode m = mode(640, 480, 60, 1), m2 = mode(800, 600, 60, 1);
	struct rvd_list_entry entry;
	struct rvd_list list = { .entries_ptr = PTR(&entry), .count = 1,
				 .entry_size = sizeof(entry) };
	struct rvd_create in;
	uint64_t generation;
	int fd, dup;

	create_init(&in, &m, 1);
	identity(&in, 7);
	in.grace_ms = 300;
	fd = create(&in);
	CHECK(fd >= 0);
	generation = in.generation;
	dup = create(&in);
	EQ(dup, -EEXIST);
	close(fd);
	EQ(xioctl(control, RVD_IOC_LIST, &list), 0);
	EQ(list.count, 1);
	EQ(entry.state, RVD_LIST_IN_GRACE);
	CHECK(entry.grace_left_ms > 0 && entry.grace_left_ms <= 300);
	EQ(entry.identity[0], 7);
	fd = create(&in);
	CHECK(fd >= 0);
	EQ(in.reattached, 1);
	EQ(in.generation, generation);
	sleep_ms(400);
	EQ(display_count(), 1);
	close(fd);
	in.modes_ptr = PTR(&m2);
	in.create_flags = RVD_CREATE_NO_REATTACH;
	fd = create(&in);
	CHECK(fd >= 0);
	EQ(in.reattached, 0);
	CHECK(in.generation > generation);
	EQ(display_count(), 1);
	close(fd);
	sleep_ms(500);
	EQ(display_count(), 0);
	/* Destroy means now. */
	in.create_flags = 0;
	fd = create(&in);
	EQ(xioctl(fd, RVD_IOC_DESTROY, NULL), 0);
	close(fd);
	EQ(display_count(), 0);
}

static void t_pool(void)
{
	struct rvd_mode m = mode(640, 480, 60, 1);
	struct rvd_create in;
	uint32_t fifth = 0;
	int fd[16], slots = 0;

	for (int i = 0; i < 16; i++) {
		create_init(&in, &m, 1);
		fd[i] = create(&in);
		CHECK(fd[i] >= 0);
		slots |= 1 << (in.assigned_slot - 1);
		if (i == 4)
			fifth = in.assigned_slot;
	}
	EQ(slots, 0xffff);
	EQ(create(&in), -ENOSPC);
	in.slot = 3;
	in.create_flags = RVD_CREATE_EXACT_SLOT;
	EQ(create(&in), -EBUSY);
	close(fd[4]);
	create_init(&in, &m, 1);
	in.slot = fifth == 1 ? 2 : 1;
	identity(&in, 9);
	in.grace_ms = 60000;
	fd[4] = create(&in);
	CHECK(fd[4] >= 0);
	EQ(in.assigned_slot, fifth);
	/* A display without an owner makes room. */
	close(fd[4]);
	create_init(&in, &m, 1);
	fd[4] = create(&in);
	CHECK(fd[4] >= 0);
	EQ(in.assigned_slot, fifth);
	for (int i = 0; i < 16; i++)
		close(fd[i]);
	EQ(display_count(), 0);
}

static void t_user_limits(void)
{
	struct rvd_mode m = mode(640, 480, 60, 1);
	struct rvd_create in;
	int fd[17], count, ret = 0;
	uint64_t start;

	/* control was opened by root; the limits go by who creates. */
	CHECK(!setresuid(1000, 1000, 1000));
	EQ(open(RVD_CONTROL_NODE, O_RDWR), -1);
	for (count = 0; count < 17; count++) {
		create_init(&in, &m, 1);
		fd[count] = ret = create(&in);
		if (ret < 0)
			break;
	}
	EQ(ret, -ENOSPC);
	EQ(count, 12);
	while (count--)
		close(fd[count]);
	start = now_ns();
	for (count = 0; count < 1000; count++) {
		create_init(&in, &m, 1);
		ret = create(&in);
		if (ret < 0)
			break;
		close(ret);
	}
	if (ret >= 0 && now_ns() - start > count * 20000000ULL)
		skip("this machine cannot create 50 displays a second");
	EQ(ret, -EAGAIN);
	note("%d creations before EAGAIN", count);
	sleep_ms(200);
	ret = create(&in);
	CHECK(ret >= 0);
	close(ret);
}

static void t_owner_death(void)
{
	int uevents = uevent_open(), out[2];
	struct rvd_create in;
	struct comp c;
	pid_t pid;

	CHECK(!pipe(out));
	pid = fork();
	if (!pid) {
		struct rvd_acquire a;
		struct setup s;

		prctl(PR_SET_PDEATHSIG, SIGKILL);
		setup_lit(&s, 640, 480, 60);
		EQ(acquire(s.fd, RVD_ACQUIRE_EXPORT, &a), 0);
		CHECK(write(out[1], &s.in, sizeof(s.in)) == sizeof(s.in));
		pause();
	}
	close(out[1]);
	CHECK(read(out[0], &in, sizeof(in)) == sizeof(in));
	EQ(comp_open(&c, in.connector_id, in.crtc_id), 0);
	EQ(display_count(), 1);
	while (uevent_hotplug(uevents, 0, 20))
		;
	kill(pid, SIGKILL);
	waitpid(pid, NULL, 0);
	CHECK(uevent_hotplug(uevents, in.connector_id, 1000));
	EQ(display_count(), 0);
	drmSetMaster(c.fd);
	CHECK(!comp_probe(&c));
	comp_close(&c);
}

/* The monitor goes while the compositor shows it, flips and changes it. */
static void t_unplug_lit(void)
{
	struct setup s;

	setup_lit(&s, 640, 480, 60);
	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	EQ(xioctl(s.fd, RVD_IOC_DESTROY, NULL), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	for (int i = 0; i < 5; i++) {
		EQ(comp_flip(&s.c, s.b[i % 2].fb), 0);
		CHECK(comp_wait_flip(&s.c, 1000));
	}
	CHECK(!comp_probe(&s.c));
	EQ(comp_off(&s.c), 0);
	teardown(&s);
}

static void t_configure(void)
{
	struct rvd_mode modes[2] = { mode(1920, 1080, 120, 1), mode(640, 480, 240, 1) };
	struct rvd_configure cfg = { .mask = RVD_CONFIGURE_MODES, .modes_ptr = PTR(modes),
				     .mode_count = 2 };
	int uevents = uevent_open();
	struct rvd_acquire a;
	struct buffer b;
	struct setup s;

	setup_lit(&s, 640, 480, 60);
	CHECK(uevent_hotplug(uevents, s.in.connector_id, 1000));
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	CHECK(uevent_hotplug(uevents, s.in.connector_id, 1000));
	EQ(uevent_hotplug(uevents, 0, 30), 0);
	CHECK(comp_probe(&s.c));
	EQ(s.c.mode.hdisplay, 1920);
	EQ(s.c.mode.vrefresh, 120);
	EQ(buffer_new(s.c.fd, &b, 1920, 1080, DRM_FORMAT_XRGB8888), 0);
	buffer_fill(&b, 77);
	EQ(comp_modeset(&s.c, &b), 0);
	expect_picture(s.fd, &b, 77);
	EQ(state(s.fd).refresh_num, 120);

	cfg.options = RVD_CONFIGURE_REPLUG;
	cfg.mode_count = 1;
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	CHECK(uevent_hotplug(uevents, s.in.connector_id, 1000));
	CHECK(!comp_probe(&s.c));
	CHECK(uevent_hotplug(uevents, s.in.connector_id, 1000));
	CHECK(comp_probe(&s.c));
	/* Not cut off from its own picture */
	EQ(comp_flip(&s.c, b.fb), 0);
	EQ(acquire(s.fd, RVD_ACQUIRE_REPEAT, &a), 0);
	buffer_free(s.c.fd, &b);
	teardown(&s);
}

static void t_flap(void)
{
	struct rvd_mode m = mode(1920, 1080, 120, 1);
	struct rvd_create in;
	struct comp c = { .fd = -1 };

	for (int i = 0; i < 500; i++) {
		int fd;

		create_init(&in, &m, 1);
		identity(&in, 1 + i % 3);
		fd = create(&in);
		CHECK(fd >= 0);
		if (c.fd < 0)
			EQ(comp_open(&c, in.connector_id, in.crtc_id), 0);
		if (i % 5 == 0)
			comp_probe(&c);
		close(fd);
	}
	EQ(display_count(), 0);
	comp_close(&c);
}

/* Many displays at once, each with its own picture */
static void t_multi(void)
{
	struct setup s[4] = {};
	struct comp *c;
	int fd = -1;

	for (int i = 0; i < 4; i++) {
		struct rvd_mode m = mode(640 + 16 * i, 480, 60 * (i + 1), 1);

		create_init(&s[i].in, &m, 1);
		s[i].fd = create(&s[i].in);
		CHECK(s[i].fd >= 0);
	}
	for (int i = 0; i < 4; i++) {
		c = &s[i].c;
		EQ(comp_open(c, s[i].in.connector_id, s[i].in.crtc_id), 0);
		/* One compositor: one file */
		if (fd < 0) {
			fd = c->fd;
		} else {
			close(c->fd);
			c->fd = fd;
		}
		CHECK(comp_probe(c));
		EQ(c->mode.hdisplay, 640 + 16 * i);
		EQ(buffer_new(fd, &s[i].b[0], c->mode.hdisplay, 480, DRM_FORMAT_XRGB8888), 0);
		buffer_fill(&s[i].b[0], 200 + i);
		EQ(comp_modeset(c, &s[i].b[0]), 0);
	}
	for (int i = 3; i >= 0; i--)
		expect_picture(s[i].fd, &s[i].b[0], 200 + i);
	EQ(xioctl(s[1].fd, RVD_IOC_DESTROY, NULL), 0);
	EQ(state(s[2].fd).flags, RVD_STATE_ACTIVE);
	EQ(state(s[2].fd).refresh_num, 180);
}

/* Time */

/* Vblanks per second and their timestamps, from the compositor's view */
static void check_rate(uint32_t num, uint32_t den, unsigned int ms)
{
	double period = 1e9 * den / num, error, rate;
	uint32_t first, width = num / den >= 480 ? 1280 : 1920;
	struct rvd_state st;
	struct rvd_stats before, after;
	uint64_t start;
	struct setup s;
	double jitter = 0;

	setup_flags(&s, width, 720, num, den, 0);
	light(&s, DRM_FORMAT_XRGB8888);
	st = state(s.fd);
	EQ(st.refresh_num, num);
	EQ(st.refresh_den, den);
	/* What the compositor computes from the mode */
	rate = s.c.mode.clock * 1000.0 / s.c.mode.htotal / s.c.mode.vtotal;
	error = rate * den / num - 1;
	CHECK(error < 1e-5 && error > -1e-5);

	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	CHECK(comp_wait_flip(&s.c, 2000));
	first = s.c.vblank;
	start = s.c.flip_ns;
	before = stats(s.fd);
	for (int i = 0; now_ns() - start < ms * 1000000ULL; i++) {
		double off;

		EQ(comp_flip(&s.c, s.b[i % 2].fb), 0);
		CHECK(comp_wait_flip(&s.c, 2000));
		off = (double)(s.c.flip_ns - start) - (s.c.vblank - first) * period;
		if (off < 0)
			off = -off;
		if (off > jitter)
			jitter = off;
	}
	after = stats(s.fd);
	/* Timestamps lie on the grid, to the microsecond DRM events have. */
	if (jitter > 1100)
		fail("a vblank %f ns off the grid", jitter);
	note("%.3f Hz: mode says %+.2f ppm, %llu vblanks, %llu missed, mean lateness %.1f us, max %.1f us",
	     (double)num / den, error * 1e6,
	     (unsigned long long)(after.vblanks - before.vblanks),
	     (unsigned long long)(after.vblanks_missed - before.vblanks_missed),
	     (after.vblank_late_sum_ns - before.vblank_late_sum_ns) / 1e3 /
		     (after.vblanks - before.vblanks),
	     after.vblank_late_max_ns / 1e3);
	teardown(&s);
}

static void t_refresh(void)
{
	check_rate(24000, 1001, 500);
	check_rate(60000, 1001, 1000);
	check_rate(60, 1, 500);
	check_rate(120000, 1001, 500);
	check_rate(143856, 1000, 500);
	check_rate(240, 1, 500);
	check_rate(480, 1, 1000);
	check_rate(500, 1, 500);
	check_rate(1000, 1, 1000);
}

/* Every mode can be represented for the compositor. */
static void t_mode_table(void)
{
	static const uint32_t sizes[][2] = {
		{ 640, 480 }, { 1170, 2532 }, { 1280, 720 }, { 1920, 1080 }, { 2560, 1440 },
		{ 2622, 1206 }, { 3440, 1440 }, { 3840, 2160 }, { 5120, 2880 }, { 7680, 4320 },
		{ 1919, 1079 }, { 16384, 16384 },
	};
	static const uint32_t rates[][2] = {
		{ 24000, 1001 }, { 30, 1 }, { 60000, 1001 }, { 60, 1 }, { 5994, 100 }, { 90, 1 },
		{ 120000, 1001 }, { 143856, 1000 }, { 165, 1 }, { 239760, 1000 }, { 360, 1 },
		{ 480, 1 }, { 1000, 1 },
	};
	double worst = 0;
	int fits = 0, not = 0;

	for (unsigned int i = 0; i < ARRAY_LEN(sizes); i++) {
		for (unsigned int j = 0; j < ARRAY_LEN(rates); j++) {
			struct rvd_mode m = mode(sizes[i][0], sizes[i][1], rates[j][0], rates[j][1]);
			struct rvd_create in;
			struct comp c;
			double error;
			int fd;

			create_init(&in, &m, 1);
			fd = create(&in);
			if (fd == -EINVAL && (double)m.width * m.height * m.refresh_num / m.refresh_den > 1.9e12) {
				not++;
				continue;
			}
			if (fd < 0)
				fail("%ux%u at %u/%u: %d", m.width, m.height, m.refresh_num,
				     m.refresh_den, fd);
			EQ(comp_open(&c, in.connector_id, in.crtc_id), 0);
			if (!comp_probe(&c))
				comp_probe(&c);
			EQ(c.mode.hdisplay, m.width);
			EQ(c.mode.vdisplay, m.height);
			error = c.mode.clock * 1000.0 / c.mode.htotal / c.mode.vtotal *
				m.refresh_den / m.refresh_num - 1;
			error = error < 0 ? -error : error;
			worst = error > worst ? error : worst;
			fits++;
			close(fd);
			comp_close(&c);
		}
	}
	note("%d modes, worst clock error %.3f ppm; %d beyond a 31 bit clock in kHz", fits, worst * 1e6, not);
	CHECK(worst < 2e-5);
}

static void t_phase(void)
{
	const uint64_t period = 10000000;
	struct rvd_phase p;
	struct setup s;
	uint64_t anchor, off, before;
	int i;

	setup_lit(&s, 640, 480, 100);
	p = phase(s.fd, (struct rvd_phase){});
	EQ(p.period_ps, period * 1000);
	EQ(p.pending_ns, 0);
	CHECK(p.next_vblank_ns > p.last_vblank_ns);

	/* Three milliseconds later, a quarter of a millisecond per vblank */
	anchor = p.last_vblank_ns + 3000000;
	p = phase(s.fd, (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_ANCHOR,
					     .anchor_ns = anchor, .max_slew_ns = 250000 });
	EQ(p.pending_ns, 3000000);
	before = p.vblank_count;
	for (i = 0; i < 40 && p.pending_ns; i++) {
		EQ(comp_flip(&s.c, s.b[i % 2].fb), 0);
		CHECK(comp_wait_flip(&s.c, 1000));
		p = phase(s.fd, (struct rvd_phase){});
	}
	note("aligned after %d flips, %llu vblanks", i,
	     (unsigned long long)(p.vblank_count - before));
	CHECK(p.vblank_count - before >= 11);
	EQ(p.pending_ns, 0);
	for (i = 0; i < 3; i++) {
		EQ(comp_flip(&s.c, s.b[i % 2].fb), 0);
		CHECK(comp_wait_flip(&s.c, 1000));
	}
	p = phase(s.fd, (struct rvd_phase){});
	off = (p.last_vblank_ns - anchor) % period;
	CHECK(off < 1000 || off > period - 1000);

	/* Anchors from boot on, and far more than 2^32 periods off at any rate */
	do {
		p = phase(s.fd, (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_ANCHOR,
						     .anchor_ns = 1 });
		CHECK(p.pending_ns >= -5000000 && p.pending_ns <= 5000000);
		before = p.vblank_count;
		p = phase(s.fd, (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_SHIFT,
						     .shift_ns = -p.pending_ns });
		/* A vblank between the two calls has moved the grid a step. */
	} while (p.vblank_count != before);
	EQ(p.pending_ns, 0);

	p = phase(s.fd, (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_RATE,
					     .rate_ppb = 1000000 });
	EQ(p.period_ps, 9990000 * 1000ULL);
	p = phase(s.fd, (struct rvd_phase){ .flags = RVD_PHASE_SET | RVD_PHASE_RATE,
					     .rate_ppb = -1000000 });
	EQ(p.period_ps, 10010000 * 1000ULL);
	teardown(&s);
}

/* 20 frames 17 ms apart; at a fixed 100 Hz that would be 20 ms. */
static void vrr_round(struct setup *s, uint64_t *shortest)
{
	uint64_t last = s->c.flip_ns, gap, longest = 0;
	int off_grid = 0, in_time = 0;

	*shortest = UINT64_MAX;
	for (int i = 0; i < 20; i++) {
		while (now_ns() < last + 17000000)
			sleep_ms(1);
		EQ(comp_flip(&s->c, s->b[i % 2].fb), 0);
		CHECK(comp_wait_flip(&s->c, 1000));
		gap = s->c.flip_ns - last;
		last = s->c.flip_ns;
		longest = gap > longest ? gap : longest;
		*shortest = gap < *shortest ? gap : *shortest;
		/* After 30 ms without a flip the display refreshes by itself. */
		if (gap < 29900000) {
			in_time++;
			gap %= 10000000;
			off_grid += gap > 200000 && gap < 9800000;
		}
	}
	note("frames 17 ms apart shown %.2f to %.2f ms apart, %d of %d not a multiple of 10 ms",
	     *shortest / 1e6, longest / 1e6, off_grid, in_time);
	CHECK(*shortest > 16900000);
	/* At a fixed rate every distance is a multiple. */
	CHECK(in_time && 4 * off_grid >= 3 * in_time);
}

static void t_vrr(void)
{
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	uint64_t last, shortest;
	struct setup s;

	setup_flags(&s, 640, 480, 100, 1, RVD_DISPLAY_VRR);
	light(&s, DRM_FORMAT_XRGB8888);
	crtc_add(&s.c, req, "VRR_ENABLED", 1);
	EQ(commit(&s.c, req, 0), 0);
	drmModeAtomicFree(req);
	EQ(state(s.fd).flags, RVD_STATE_ACTIVE | RVD_STATE_VRR);
	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	/*
	 * At least one frame must show within 2.5 ms of its commit, which comes 17 ms
	 * after the frame before; a second round is for machines that pause. A debug
	 * kernel with KASAN and lockdep is slower than that when emulated: there it is
	 * only noted.
	 */
	for (int round = 0; round < 2; round++) {
		vrr_round(&s, &shortest);
		if (shortest < 19500000)
			break;
	}
	if (access("/proc/lockdep_stats", F_OK))
		CHECK(shortest < 19500000);
	else if (shortest >= 19500000)
		note("later than 2.5 ms after the commit; not judged with lockdep");
	last = s.c.flip_ns;
	/* Never faster than the mode */
	for (int i = 0; i < 10; i++) {
		EQ(comp_flip(&s.c, s.b[i % 2].fb), 0);
		CHECK(comp_wait_flip(&s.c, 1000));
		if (i)
			CHECK(s.c.flip_ns - last >= 9998000);
		last = s.c.flip_ns;
	}
	teardown(&s);
}

static void t_at_vblank(void)
{
	struct rvd_acquire a;
	struct setup s;
	uint64_t start, ready;

	setup_flags(&s, 640, 480, 10, 1, RVD_DISPLAY_AT_VBLANK);
	light(&s, DRM_FORMAT_XRGB8888);
	CHECK(wait_fd(s.fd, POLLIN, 1000) & POLLIN);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	CHECK(wait_fd(s.fd, POLLIN, 1000) & POLLIN);
	EQ(acquire(s.fd, 0, &a), 0);
	start = now_ns();
	EQ(comp_flip(&s.c, s.b[0].fb), 0);
	EQ(acquire(s.fd, 0, &a), -EAGAIN);
	CHECK(wait_fd(s.fd, POLLIN, 1000) & POLLIN);
	ready = now_ns();
	EQ(acquire(s.fd, 0, &a), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	CHECK(ready > start + 50000000);
	/* The prediction in the frame was right. */
	CHECK(a.vblank_ns / 1000 - s.c.flip_ns / 1000 + 2 <= 4);
	teardown(&s);
}

static void t_standby(void)
{
	struct rvd_configure cfg = { .mask = RVD_CONFIGURE_FLAGS, .flags = RVD_DISPLAY_STANDBY };
	struct rvd_acquire a;
	struct setup s;
	uint64_t start;
	int flips = 0;

	setup_lit(&s, 640, 480, 120);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	state(s.fd);
	EQ(comp_flip(&s.c, s.b[0].fb), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	start = now_ns();
	while (now_ns() - start < 1000000000) {
		EQ(comp_flip(&s.c, s.b[++flips % 2].fb), 0);
		CHECK(comp_wait_flip(&s.c, 1000));
	}
	note("%d frames per second in standby", flips);
	CHECK(flips <= 6);
	EQ(wait_fd(s.fd, POLLIN, 0), 0);

	/* Back at once, with the picture that is on the screen */
	cfg.flags = 0;
	EQ(comp_flip(&s.c, s.b[++flips % 2].fb), 0);
	start = now_ns();
	EQ(xioctl(s.fd, RVD_IOC_CONFIGURE, &cfg), 0);
	CHECK(wait_fd(s.fd, POLLIN, 1000) & POLLIN);
	EQ(acquire(s.fd, 0, &a), 0);
	note("frame %.1f us after leaving standby", (now_ns() - start) / 1e3);
	CHECK(comp_wait_flip(&s.c, 1000));
	CHECK(s.c.flip_ns - start < 100000000 || s.c.flip_ns < start);
	teardown(&s);
}

/* Buffers of other devices, and fences */

struct vgem_fence_attach { uint32_t handle, flags, out_fence, pad; };
struct vgem_fence_signal { uint32_t fence, flags; };
#define VGEM_FENCE_ATTACH _IOWR('d', 0x41, struct vgem_fence_attach)
#define VGEM_FENCE_SIGNAL _IOW('d', 0x42, struct vgem_fence_signal)

static int open_vgem(void)
{
	(void)!system("modprobe vgem 2>/dev/null");
	for (int i = 0; i < 16; i++) {
		char path[32];
		drmVersionPtr version;
		bool vgem;
		int fd;

		snprintf(path, sizeof(path), "/dev/dri/card%d", i);
		fd = open(path, O_RDWR | O_CLOEXEC);
		if (fd < 0)
			continue;
		version = drmGetVersion(fd);
		vgem = version && !strcmp(version->name, "vgem");
		drmFreeVersion(version);
		if (vgem)
			return fd;
		close(fd);
	}
	return -1;
}

static bool same_file(int a, int b)
{
	struct stat sa, sb;

	return !fstat(a, &sa) && !fstat(b, &sb) && sa.st_ino == sb.st_ino && sa.st_dev == sb.st_dev;
}

/* A framebuffer on a DMA-BUF of someone else */
static void import(struct setup *s, struct buffer *b, int dmabuf, uint32_t width, uint32_t height,
		   uint32_t pitch, uint64_t modifier, uint32_t flags)
{
	*b = (struct buffer){ .width = width, .height = height, .format = DRM_FORMAT_XRGB8888,
			      .pitch = pitch, .modifier = modifier };
	EQ(drmPrimeFDToHandle(s->c.fd, dmabuf, &b->handle), 0);
	EQ(buffer_add_fb(s->c.fd, b, flags), 0);
}

static bool plane_lists(struct comp *c, uint32_t format, uint64_t modifier)
{
	drmModePropertyBlobPtr blob =
		drmModeGetPropertyBlob(c->fd, prop_value(c->fd, c->primary, DRM_MODE_OBJECT_PLANE,
							 "IN_FORMATS"));
	drmModeFormatModifierIterator i = { 0 };
	bool found = false;

	while (blob && !found && drmModeFormatModifierBlobIterNext(blob, &i))
		found = i.fmt == format && i.mod == modifier;
	drmModeFreePropertyBlob(blob);
	return found;
}

static void t_import_udmabuf(void)
{
	size_t size = 640 * 4 * 480;	/* 300 pages */
	int memfd = memfd_create("buffer", MFD_ALLOW_SEALING), dev, dmabuf;
	struct udmabuf_create create = { .memfd = memfd, .size = size };
	struct rvd_acquire a;
	struct buffer b;
	struct setup s;
	uint8_t *map;

	dev = open("/dev/udmabuf", O_RDWR);
	if (dev < 0)
		skip("no /dev/udmabuf");
	CHECK(!ftruncate(memfd, size));
	CHECK(!fcntl(memfd, F_ADD_SEALS, F_SEAL_SHRINK));
	map = mmap(NULL, size, PROT_READ | PROT_WRITE, MAP_SHARED, memfd, 0);
	for (size_t i = 0; i < size; i++)
		map[i] = pattern(33, i);
	dmabuf = ioctl(dev, UDMABUF_CREATE, &create);
	CHECK(dmabuf >= 0);

	setup_flags(&s, 640, 480, 60, 1, RVD_DISPLAY_CURSOR);
	import(&s, &b, dmabuf, 640, 480, 2560, 0, DRM_MODE_FB_MODIFIERS);
	EQ(comp_modeset(&s.c, &b), 0);
	EQ(acquire(s.fd, RVD_ACQUIRE_EXPORT, &a), 0);
	CHECK(a.frame_flags & RVD_FRAME_IMPORTED);
	CHECK(!(a.frame_flags & RVD_FRAME_NO_MODIFIER));
	/* Not a copy, not a wrapper: the very DMA-BUF */
	CHECK(same_file(a.fds[0], dmabuf));
	close_fds(&a);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	EQ(acquire(s.fd, RVD_ACQUIRE_REPEAT, &a), 0);
	{
		struct rvd_export e = { .frame_id = a.frame_id };

		EQ(a.fds[0], -1);
		EQ(xioctl(s.fd, RVD_IOC_EXPORT, &e), 0);
		EQ(e.num_planes, 1);
		CHECK(same_file(e.fds[0], dmabuf));
		close(e.fds[0]);
	}
	buffer_free(s.c.fd, &b);

	/* Layouts that only a GPU can read pass through too. */
	import(&s, &b, dmabuf, 640, 480, 2560, I915_FORMAT_MOD_X_TILED, DRM_MODE_FB_MODIFIERS);
	EQ(comp_modeset(&s.c, &b), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.modifier, I915_FORMAT_MOD_X_TILED);
	buffer_free(s.c.fd, &b);
	/*
	 * NVIDIA's from Turing on, block heights 1 to 32, as nouveau and NVIDIA's
	 * driver list them. One udmabuf stands in for the GPU's buffer.
	 */
	for (uint64_t modifier = 0x0300000000606010; modifier <= 0x0300000000606015; modifier++) {
		CHECK(plane_lists(&s.c, DRM_FORMAT_XRGB8888, modifier));
		CHECK(plane_lists(&s.c, DRM_FORMAT_XRGB2101010, modifier));
		import(&s, &b, dmabuf, 640, 480, 2560, modifier, DRM_MODE_FB_MODIFIERS);
		EQ(comp_modeset(&s.c, &b), 0);
		EQ(acquire(s.fd, RVD_ACQUIRE_EXPORT, &a), 0);
		CHECK(a.modifier == modifier);
		CHECK(same_file(a.fds[0], dmabuf));
		close_fds(&a);
		EQ(release(s.fd, a.frame_id, NULL), 0);
		buffer_free(s.c.fd, &b);
	}
	import(&s, &b, dmabuf, 640, 480, 2560, 0, 0);
	EQ(comp_modeset(&s.c, &b), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	CHECK(a.frame_flags & RVD_FRAME_NO_MODIFIER);
	EQ(a.modifier, DRM_FORMAT_MOD_INVALID);

	/* The buffer outlives its maker's references. */
	close(dmabuf);
	close(memfd);
	EQ(acquire(s.fd, RVD_ACQUIRE_EXPORT | RVD_ACQUIRE_REPEAT, &a), 0);
	map = mmap(NULL, size, PROT_READ, MAP_SHARED, a.fds[0], 0);
	CHECK(map != MAP_FAILED);
	EQ(map[1000], pattern(33, 1000));
	buffer_free(s.c.fd, &b);

	/* Compressed ones do not: their metadata planes have no place in a frame. */
	b = (struct buffer){ .width = 640, .height = 480, .format = DRM_FORMAT_XRGB8888,
			     .pitch = 2560, .modifier = I915_FORMAT_MOD_Y_TILED_CCS };
	EQ(drmPrimeFDToHandle(s.c.fd, a.fds[0], &b.handle), 0);
	CHECK(buffer_add_fb(s.c.fd, &b, DRM_MODE_FB_MODIFIERS) < 0);
	teardown(&s);
}

/* The compositor's GPU is still drawing when it commits. */
static void t_fences(void)
{
	struct drm_mode_create_dumb dumb = { .width = 640, .height = 480, .bpp = 32 };
	struct vgem_fence_attach attach = { .flags = 1 };
	struct vgem_fence_signal signal = {};
	struct dma_buf_export_sync_file sync = { .flags = DMA_BUF_SYNC_READ, .fd = -1 };
	int vgem = open_vgem(), dmabuf;
	struct rvd_acquire a;
	struct buffer b;
	struct setup s;
	uint64_t start;

	if (vgem < 0)
		skip("no vgem");
	EQ(drmIoctl(vgem, DRM_IOCTL_MODE_CREATE_DUMB, &dumb), 0);
	EQ(drmPrimeHandleToFD(vgem, dumb.handle, DRM_CLOEXEC | DRM_RDWR, &dmabuf), 0);
	setup_lit(&s, 640, 480, 60);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	import(&s, &b, dmabuf, 640, 480, dumb.pitch, 0, DRM_MODE_FB_MODIFIERS);

	/* Implicit: a write fence in the buffer. The frame does not wait for it. */
	attach.handle = dumb.handle;
	EQ(drmIoctl(vgem, VGEM_FENCE_ATTACH, &attach), 0);
	start = now_ns();
	EQ(comp_flip(&s.c, b.fb), 0);
	EQ(acquire(s.fd, RVD_ACQUIRE_EXPORT, &a), 0);
	note("frame %.1f us after the commit, rendering not done", (now_ns() - start) / 1e3);
	CHECK(a.frame_flags & RVD_FRAME_FENCED);
	CHECK(a.fence_fd >= 0);
	EQ(wait_fd(a.fence_fd, POLLIN, 100), 0);
	/* The flip does wait. */
	EQ(comp_wait_flip(&s.c, 50), 0);
	signal.fence = attach.out_fence;
	EQ(drmIoctl(vgem, VGEM_FENCE_SIGNAL, &signal), 0);
	CHECK(wait_fd(a.fence_fd, POLLIN, 100) & POLLIN);
	CHECK(comp_wait_flip(&s.c, 1000));
	close_fds(&a);
	EQ(release(s.fd, a.frame_id, NULL), 0);

	/* Explicit: IN_FENCE_FD */
	attach.flags = 1;
	EQ(drmIoctl(vgem, VGEM_FENCE_ATTACH, &attach), 0);
	EQ(ioctl(dmabuf, DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &sync), 0);
	{
		drmModeAtomicReqPtr req = drmModeAtomicAlloc();

		plane_add(&s.c, req, s.c.primary, "FB_ID", s.b[1].fb);
		plane_add(&s.c, req, s.c.primary, "IN_FENCE_FD", sync.fd);
		EQ(commit(&s.c, req, DRM_MODE_ATOMIC_NONBLOCK | DRM_MODE_PAGE_FLIP_EVENT), 0);
		drmModeAtomicFree(req);
	}
	EQ(acquire(s.fd, 0, &a), 0);
	CHECK(a.frame_flags & RVD_FRAME_FENCED);
	EQ(wait_fd(a.fence_fd, POLLIN, 20), 0);
	signal.fence = attach.out_fence;
	EQ(drmIoctl(vgem, VGEM_FENCE_SIGNAL, &signal), 0);
	CHECK(wait_fd(a.fence_fd, POLLIN, 100) & POLLIN);
	CHECK(comp_wait_flip(&s.c, 1000));
	EQ(release(s.fd, a.frame_id, NULL), 0);

	/* The consumer's GPU is still reading: its fence is in the compositor's buffer. */
	EQ(comp_flip(&s.c, b.fb), 0);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(a.fence_fd, -1);
	{
		struct drm_mode_create_dumb other = { .width = 64, .height = 64, .bpp = 32 };
		struct rvd_release r = { .frame_id = a.frame_id };
		int other_buf;

		EQ(drmIoctl(vgem, DRM_IOCTL_MODE_CREATE_DUMB, &other), 0);
		EQ(drmPrimeHandleToFD(vgem, other.handle, DRM_CLOEXEC | DRM_RDWR, &other_buf), 0);
		attach.handle = other.handle;
		attach.flags = 1;
		EQ(drmIoctl(vgem, VGEM_FENCE_ATTACH, &attach), 0);
		EQ(ioctl(other_buf, DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &sync), 0);
		EQ(wait_fd(dmabuf, POLLOUT, 0), POLLOUT);
		r.fence_fd = sync.fd;
		EQ(xioctl(s.fd, RVD_IOC_RELEASE, &r), 0);
		EQ(wait_fd(dmabuf, POLLOUT, 20), 0);
		signal.fence = attach.out_fence;
		EQ(drmIoctl(vgem, VGEM_FENCE_SIGNAL, &signal), 0);
		CHECK(wait_fd(dmabuf, POLLOUT, 100) & POLLOUT);
	}
	CHECK(comp_wait_flip(&s.c, 1000));
	teardown(&s);
}

static void t_crc(void)
{
	char path[128], line[64] = {}, first[32], second[32];
	drmModeAtomicReqPtr req;
	struct buffer rotated;
	struct setup s;
	int f;

	setup_flags(&s, 320, 240, 60, 1, RVD_DISPLAY_TRANSFORM);
	light(&s, DRM_FORMAT_XRGB8888);
	/* The same picture upside down, so that turning it gives the same CRC */
	EQ(buffer_new(s.c.fd, &rotated, 320, 240, DRM_FORMAT_XBGR8888), 0);
	for (int y = 0; y < 240; y++)
		for (int x = 0; x < 320; x++) {
			uint32_t px = ((uint32_t *)s.b[0].map)[y * s.b[0].pitch / 4 + x];

			px = (px & 0xff00) | (px >> 16 & 0xff) | (px & 0xff) << 16;
			((uint32_t *)rotated.map)[(239 - y) * rotated.pitch / 4 + 319 - x] = px;
		}
	snprintf(path, sizeof(path), "/sys/kernel/debug/dri/%u/crtc-%u/crc/data",
		 driver_info().drm_minor, s.in.assigned_slot - 1);
	f = open(path, O_RDONLY);
	if (f < 0)
		skip("no %s", path);
	CHECK(read(f, line, sizeof(line) - 1) > 0);
	EQ(sscanf(line, "%*s %31s", first), 1);
	req = drmModeAtomicAlloc();
	plane_add(&s.c, req, s.c.primary, "FB_ID", rotated.fb);
	plane_add(&s.c, req, s.c.primary, "rotation", DRM_MODE_ROTATE_180);
	EQ(commit(&s.c, req, 0), 0);
	drmModeAtomicFree(req);
	for (int i = 0; i < 20; i++)
		CHECK(read(f, line, sizeof(line) - 1) > 0);
	EQ(sscanf(line, "%*s %31s", second), 1);
	note("%s, turned and in another format %s", first, second);
	EQ(strcmp(first, second), 0);
	close(f);
	teardown(&s);
}

/* Unload while everything is in use */
static void t_unbind(void)
{
	struct rvd_mode m = mode(640, 480, 60, 1);
	struct rvd_acquire a, a2;
	struct rvd_create in;
	struct rvd_stats st;
	struct setup s;
	int f;

	setup_lit(&s, 640, 480, 60);
	EQ(acquire(s.fd, RVD_ACQUIRE_EXPORT, &a), 0);
	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	f = open("/sys/bus/platform/drivers/rubylight-vdisplay/unbind", O_WRONLY);
	CHECK(f >= 0);
	CHECK(write(f, "rubylight-vdisplay", 18) == 18);
	close(f);
	CHECK(wait_fd(s.fd, POLLIN, 0) & POLLHUP);
	EQ(acquire(s.fd, 0, &a2), -ENODEV);
	EQ(xioctl(s.fd, RVD_IOC_STATS, &st), -ENODEV);
	create_init(&in, &m, 1);
	EQ(create(&in), -ENODEV);
	EQ(open(RVD_CONTROL_NODE, O_RDWR), -1);
	CHECK(comp_flip(&s.c, s.b[0].fb) < 0);
	/* What was handed out stays valid. */
	{
		uint8_t *map = mmap(NULL, 640 * 480 * 4, PROT_READ, MAP_SHARED, a.fds[0], 0);

		CHECK(map != MAP_FAILED);
		EQ(map[5000], pattern(1, 5000));
	}
	EQ(release(s.fd, a.frame_id, NULL), 0);
	close_fds(&a);
	close(control);
	teardown(&s);
	f = open("/sys/bus/platform/drivers/rubylight-vdisplay/bind", O_WRONLY);
	CHECK(write(f, "rubylight-vdisplay", 18) == 18);
	close(f);
	control = control_open();
	CHECK(control >= 0);
	setup_lit(&s, 640, 480, 60);
	expect_picture(s.fd, &s.b[0], 1);
	teardown(&s);
}

/* Random */

static uint64_t rng = 88172645463325252ull;

static uint64_t rnd(void)
{
	rng ^= rng << 13;
	rng ^= rng >> 7;
	rng ^= rng << 17;
	return rng;
}

static uint64_t odd_value(void *page)
{
	static const uint64_t values[] = { 0, 1, 2, 3, 8, 16, 60, 128, 640, 1000, 1024, 65536,
					   0x7fffffff, 0xffffffff, UINT64_MAX, 1ull << 63 };

	switch (rnd() % 4) {
	case 0:
		return PTR(page) + rnd() % 4096;
	case 1:
		return rnd();
	default:
		return values[rnd() % ARRAY_LEN(values)];
	}
}

struct fuzz {
	struct setup *s;
	bool flips;		/* this thread is the compositor too */
	uint64_t end;
	unsigned int ok, total, created;
};

static void *fuzz(void *arg)
{
	struct fuzz *f = arg;
	struct setup *s = f->s;
	static const uint32_t display_cmds[] = {
		RVD_IOC_CONFIGURE, RVD_IOC_STATE, RVD_IOC_ACQUIRE, RVD_IOC_EXPORT, RVD_IOC_RELEASE,
		RVD_IOC_CURSOR, RVD_IOC_COLOR, RVD_IOC_STATS, RVD_IOC_PHASE,
	};
	static const uint32_t control_cmds[] = { RVD_IOC_INFO, RVD_IOC_CREATE, RVD_IOC_LIST };
	struct rvd_mode *page;
	union {
		uint32_t u32[256];
		uint64_t u64[128];
		struct rvd_create create;
		struct rvd_list list;
		struct rvd_release release;
	} data;

	page = mmap(NULL, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	mprotect((char *)page + 4096, 4096, PROT_NONE);
	while (now_ns() < f->end) {
		bool on_control = rnd() % 4 == 0;
		uint32_t cmd = on_control ? control_cmds[rnd() % ARRAY_LEN(control_cmds)] :
					    display_cmds[rnd() % ARRAY_LEN(display_cmds)];
		uint32_t size = _IOC_SIZE(cmd);
		int ret;

		for (int i = 0; i < 64; i++)
			page[i] = mode(640, 480, 60, 1);
		memset(&data, 0, sizeof(data));
		/* Mostly valid, a few fields wrong */
		if (cmd == RVD_IOC_CREATE)
			create_init(&data.create, page, 1 + rnd() % 3);
		if (cmd == RVD_IOC_LIST)
			data.list.entry_size = sizeof(struct rvd_list_entry);
		if (cmd == RVD_IOC_RELEASE || cmd == RVD_IOC_EXPORT)
			data.u64[0] = rnd() % 100;
		if (cmd == RVD_IOC_RELEASE)
			data.release.fence_fd = -1;
		for (int n = rnd() % 4; n > 0; n--) {
			uint64_t v = odd_value(page);

			if (rnd() & 1)
				data.u64[rnd() % (size / 8)] = v;
			else
				data.u32[rnd() % (size / 4)] = v;
		}
		if (rnd() % 16 == 0)
			cmd = _IOC(_IOC_DIR(cmd), RVD_IOC_MAGIC, _IOC_NR(cmd), rnd() % sizeof(data));
		if (rnd() % 64 == 0)
			cmd = rnd();
		ret = xioctl(on_control ? control : s->fd, cmd, &data);
		f->total++;
		f->ok += !ret;
		if (!ret && on_control && _IOC_NR(cmd) == _IOC_NR(RVD_IOC_CREATE)) {
			f->created++;
			/* Not for minutes: the end of the test looks for leaked displays. */
			if (data.create.grace_ms > 50) {
				struct rvd_configure in = { .mask = RVD_CONFIGURE_GRACE,
							    .grace_ms = rnd() % 50 };

				EQ(xioctl(data.create.fd, RVD_IOC_CONFIGURE, &in), 0);
			}
			close(data.create.fd);
		}
		if (f->flips && rnd() % 8 == 0 &&
		    comp_flip(&s->c, s->b[rnd() % 4].fb) == 0)
			comp_wait_flip(&s->c, 1000);
		/* fds from acquire and export */
		for (int fd = 20; f->total % 64 == 0 && fd < 200; fd++)
			close(fd);
		if (stats(s->fd).held_now == 8)
			for (uint64_t id = stats(s->fd).frames, n = 0; n < 200 && id; n++, id--)
				release(s->fd, id, NULL);
	}
	munmap(page, 8192);
	return NULL;
}

/* Two threads, so that calls also race with each other. RVD_FUZZ_SECONDS: how long. */
/* Grace periods of a few ms may still run; a leaked display never goes. */
static void only_display(void)
{
	uint64_t end = now_ns() + 2000000000;

	while (display_count() > 1 && now_ns() < end)
		sleep_ms(1);
	EQ(display_count(), 1);
}

static void t_fuzz(void)
{
	const char *seconds = getenv("RVD_FUZZ_SECONDS");
	struct setup s;
	struct fuzz f[2] = { { .s = &s, .flips = true }, { .s = &s } };
	pthread_t other;

	setup_lit(&s, 640, 480, 240);
	f[0].end = f[1].end = now_ns() + (seconds ? atoi(seconds) : 15) * 1000000000ull;
	CHECK(!pthread_create(&other, NULL, fuzz, &f[1]));
	fuzz(&f[0]);
	pthread_join(other, NULL);
	note("%u ioctls, %u succeeded, %u displays created", f[0].total + f[1].total,
	     f[0].ok + f[1].ok, f[0].created + f[1].created);
	CHECK(f[0].ok + f[1].ok > 100);
	only_display();
	teardown(&s);
}

struct stress {
	struct setup *s;
	volatile bool stop;
	unsigned long count[6];
};

static void *stress_flip(void *arg)
{
	struct stress *st = arg;

	while (!st->stop) {
		if (comp_flip(&st->s->c, st->s->b[rnd() % 4].fb) == 0)
			comp_wait_flip(&st->s->c, 2000);
		st->count[0]++;
	}
	return NULL;
}

static void *stress_consume(void *arg)
{
	struct stress *st = arg;
	struct rvd_acquire a;

	while (!st->stop) {
		wait_fd(st->s->fd, POLLIN, 10);
		if (acquire(st->s->fd, RVD_ACQUIRE_EXPORT | RVD_ACQUIRE_REPEAT, &a) == 0) {
			close_fds(&a);
			release(st->s->fd, a.frame_id, NULL);
			st->count[1]++;
		}
	}
	return NULL;
}

static void *stress_configure(void *arg)
{
	struct stress *st = arg;
	struct rvd_mode m[2] = { mode(640, 480, 480, 1), mode(800, 600, 60, 1) };

	while (!st->stop) {
		struct rvd_configure cfg = {
			.mask = RVD_CONFIGURE_FLAGS | RVD_CONFIGURE_HOLD | RVD_CONFIGURE_MODES,
			.flags = rnd() & RVD_DISPLAY_FLAGS & ~RVD_DISPLAY_STANDBY,
			.hold_vblanks = rnd() % 5,
			.modes_ptr = PTR(m),
			.mode_count = 1 + rnd() % 2,
		};
		struct rvd_phase p = { .flags = RVD_PHASE_SET | RVD_PHASE_SHIFT | RVD_PHASE_RATE,
				       .shift_ns = (int64_t)(rnd() % 2000000) - 1000000,
				       .rate_ppb = (int)(rnd() % 10000000) - 5000000 };

		xioctl(st->s->fd, RVD_IOC_CONFIGURE, &cfg);
		xioctl(st->s->fd, RVD_IOC_PHASE, &p);
		st->count[2]++;
	}
	return NULL;
}

static void *stress_create(void *arg)
{
	struct stress *st = arg;
	struct rvd_mode m = mode(640, 480, 60, 1);
	struct rvd_create in;

	while (!st->stop) {
		int fd;

		create_init(&in, &m, 1);
		identity(&in, 1 + rnd() % 4);
		in.grace_ms = rnd() % 4 ? 0 : rnd() % 20;
		in.create_flags = rnd() % 4 ? 0 : RVD_CREATE_NO_REATTACH;
		fd = create(&in);
		if (fd >= 0) {
			st->count[3]++;
			close(fd);
		}
	}
	return NULL;
}

static void *stress_probe(void *arg)
{
	struct stress *st = arg;

	while (!st->stop) {
		drmModeResPtr res = drmModeGetResources(st->s->c.fd);

		for (int i = 0; res && i < res->count_connectors; i++)
			drmModeFreeConnector(drmModeGetConnector(st->s->c.fd, res->connectors[i]));
		drmModeFreeResources(res);
		st->count[4]++;
	}
	return NULL;
}

static void *stress_modeset(void *arg)
{
	struct stress *st = arg;

	while (!st->stop) {
		struct comp c = st->s->c;

		c.mode_blob = 0;
		sleep_ms(20);
		comp_off(&c);
		c.mode_blob = 0;
		comp_modeset(&c, &st->s->b[0]);
		st->count[5]++;
	}
	return NULL;
}

static void t_stress(void)
{
	void *(*threads[])(void *) = { stress_flip, stress_consume, stress_configure, stress_create,
				       stress_create, stress_probe, stress_modeset };
	pthread_t id[ARRAY_LEN(threads)];
	struct setup s;
	struct stress st = { .s = &s };

	setup_lit(&s, 640, 480, 480);
	for (unsigned int i = 0; i < ARRAY_LEN(threads); i++)
		CHECK(!pthread_create(&id[i], NULL, threads[i], &st));
	sleep_ms(20000);
	st.stop = true;
	for (unsigned int i = 0; i < ARRAY_LEN(threads); i++)
		pthread_join(id[i], NULL);
	note("%lu flips, %lu frames, %lu configures, %lu displays, %lu probes, %lu mode sets",
	     st.count[0], st.count[1], st.count[2], st.count[3], st.count[4], st.count[5]);
	EQ(comp_modeset(&s.c, &s.b[0]), 0);
	only_display();
	teardown(&s);
}

/* Freeze and thaw with the display lit */
static void t_suspend(void)
{
	struct rvd_acquire a;
	struct setup s;
	int f;

	setup_lit(&s, 640, 480, 60);
	EQ(acquire(s.fd, 0, &a), 0);
	EQ(release(s.fd, a.frame_id, NULL), 0);
	f = open("/sys/power/pm_test", O_WRONLY);
	if (f < 0 || write(f, "devices", 7) != 7)
		skip("no pm_test");
	close(f);
	f = open("/sys/power/state", O_WRONLY);
	if (write(f, "freeze", 6) != 6)
		skip("cannot suspend: %s", strerror(errno));
	close(f);
	EQ(state(s.fd).flags, RVD_STATE_ACTIVE);
	expect_picture(s.fd, &s.b[0], 1);
	EQ(comp_flip(&s.c, s.b[1].fb), 0);
	CHECK(comp_wait_flip(&s.c, 1000));
	expect_picture(s.fd, &s.b[1], 2);
	teardown(&s);
}

/*
 * Leaves displays in their grace period behind, one of them displaced by the
 * same client's next. For unload.sh, which unloads the module under them.
 */
static void t_leave_grace(void)
{
	const char *ms = getenv("RVD_GRACE_MS");
	struct rvd_mode m = mode(1280, 720, 60, 1);

	for (int i = 0; i < 6; i++) {
		struct rvd_create in;
		int fd;

		create_init(&in, &m, 1);
		identity(&in, 200 + i / 2);
		in.grace_ms = ms ? atoi(ms) : 2000;
		in.create_flags = i % 2 ? RVD_CREATE_NO_REATTACH : 0;
		fd = create(&in);
		CHECK(fd >= 0);
		EQ(in.reattached, 0);
		close(fd);
	}
}

static const struct {
	const char *name;
	void (*run)(void);
} tests[] = {
	{ "info", t_info },
	{ "create-destroy", t_create_destroy },
	{ "edid", t_edid },
	{ "invalid", t_invalid },
	{ "create-fault", t_create_fault },
	{ "frame", t_frame },
	{ "dumb-pitch", t_dumb_pitch },
	{ "formats", t_formats },
	{ "newest-wins", t_newest_wins },
	{ "overrun", t_overrun },
	{ "damage", t_damage },
	{ "cursor", t_cursor },
	{ "hdr", t_hdr },
	{ "color", t_color },
	{ "transform", t_transform },
	{ "uevents", t_uevents },
	{ "identity", t_identity },
	{ "grace", t_grace },
	{ "pool", t_pool },
	{ "user-limits", t_user_limits },
	{ "owner-death", t_owner_death },
	{ "unplug-lit", t_unplug_lit },
	{ "configure", t_configure },
	{ "flap", t_flap },
	{ "multi", t_multi },
	{ "refresh", t_refresh },
	{ "mode-table", t_mode_table },
	{ "phase", t_phase },
	{ "vrr", t_vrr },
	{ "at-vblank", t_at_vblank },
	{ "standby", t_standby },
	{ "import-udmabuf", t_import_udmabuf },
	{ "fences", t_fences },
	{ "crc", t_crc },
	{ "unbind", t_unbind },
	{ "suspend", t_suspend },
	{ "fuzz", t_fuzz },
	{ "stress", t_stress },
	{ "leave-grace", t_leave_grace },
};

int main(int argc, char **argv)
{
	unsigned int failed = 0, skipped = 0, ran = 0;

	if (argc > 1 && !strcmp(argv[1], "-l")) {
		for (unsigned int i = 0; i < ARRAY_LEN(tests); i++)
			puts(tests[i].name);
		return 0;
	}
	for (unsigned int i = 0; i < ARRAY_LEN(tests); i++) {
		bool wanted = argc == 1;
		int status;
		pid_t pid;

		for (int j = 1; j < argc; j++)
			wanted |= !strcmp(argv[j], tests[i].name);
		if (!wanted)
			continue;
		ran++;
		fflush(stdout);
		pid = fork();
		if (!pid) {
			prctl(PR_SET_PDEATHSIG, SIGKILL);
			alarm(120);
			control = control_open();
			if (control < 0)
				fail("no control node: %s", strerror(-control));
			tests[i].run();
			fflush(stdout);
			_exit(0);
		}
		waitpid(pid, &status, 0);
		if (WIFEXITED(status) && WEXITSTATUS(status) == 77) {
			skipped++;
			printf("ok %u %s # SKIP\n", ran, tests[i].name);
		} else if (status) {
			failed++;
			printf("not ok %u %s%s\n", ran, tests[i].name,
			       WIFSIGNALED(status) ? " (killed)" : "");
		} else {
			printf("ok %u %s\n", ran, tests[i].name);
		}
	}
	printf("1..%u\n# %u failed, %u skipped\n", ran, failed, skipped);
	return failed != 0;
}

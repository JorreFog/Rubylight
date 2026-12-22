/* SPDX-License-Identifier: GPL-2.0-only */
/* A minimal compositor and consumer for the tests and benchmarks. */
#ifndef COMP_H
#define COMP_H

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <linux/netlink.h>

#include <drm_fourcc.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

#include "rubylight_vdisplay.h"

#define PTR(p) ((uint64_t)(uintptr_t)(p))
#define ARRAY_LEN(a) (sizeof(a) / sizeof((a)[0]))

static inline uint64_t now_ns(void)
{
	struct timespec ts;

	clock_gettime(CLOCK_MONOTONIC, &ts);
	return ts.tv_sec * 1000000000ULL + ts.tv_nsec;
}

static inline void sleep_ms(unsigned int ms)
{
	struct timespec ts = { ms / 1000, ms % 1000 * 1000000L };

	while (nanosleep(&ts, &ts) && errno == EINTR)
		;
}

/* ioctl that returns -errno */
static inline int xioctl(int fd, unsigned long cmd, void *arg)
{
	int ret;

	do
		ret = ioctl(fd, cmd, arg);
	while (ret < 0 && errno == EINTR);
	return ret < 0 ? -errno : ret;
}

static inline int wait_fd(int fd, short events, int ms)
{
	struct pollfd p = { .fd = fd, .events = events };
	int ret = poll(&p, 1, ms);

	return ret <= 0 ? 0 : p.revents;
}

/* The compositor */

struct buffer {
	uint32_t width, height, format, pitch, handle, fb;
	uint64_t size, modifier;
	void *map;
};

struct comp {
	int fd;
	uint32_t connector, crtc, primary, cursor;
	drmModeModeInfo mode;
	uint32_t mode_blob;
	uint32_t vblank;	/* of the last flip event */
	uint64_t flip_ns;
	unsigned int flips;
};

static inline int open_card(void)
{
	for (int i = 0; i < 16; i++) {
		char path[32];
		drmVersionPtr version;
		bool ours;
		int fd;

		snprintf(path, sizeof(path), "/dev/dri/card%d", i);
		fd = open(path, O_RDWR | O_CLOEXEC);
		if (fd < 0)
			continue;
		version = drmGetVersion(fd);
		ours = version && !strcmp(version->name, RVD_DRM_DRIVER_NAME);
		drmFreeVersion(version);
		if (ours)
			return fd;
		close(fd);
	}
	return -ENODEV;
}

/*
 * Property ids by object and name, kept as compositors keep them. Only for
 * programs that never see the module reloaded.
 */
static bool cache_props;

static inline uint32_t prop_id(int fd, uint32_t object, uint32_t type, const char *name,
			       uint64_t *value)
{
	static struct {
		uint32_t object, id;
		char name[32];
	} known[64];
	static unsigned int count;

	for (unsigned int i = 0; cache_props && !value && i < count; i++)
		if (known[i].object == object && !strcmp(known[i].name, name))
			return known[i].id;
	drmModeObjectPropertiesPtr props = drmModeObjectGetProperties(fd, object, type);
	uint32_t id = 0;

	for (uint32_t i = 0; props && i < props->count_props && !id; i++) {
		drmModePropertyPtr prop = drmModeGetProperty(fd, props->props[i]);

		if (prop && !strcmp(prop->name, name)) {
			id = prop->prop_id;
			if (value)
				*value = props->prop_values[i];
		}
		drmModeFreeProperty(prop);
	}
	drmModeFreeObjectProperties(props);
	if (cache_props && id && count < ARRAY_LEN(known)) {
		known[count].object = object;
		known[count].id = id;
		snprintf(known[count++].name, sizeof(known[0].name), "%s", name);
	}
	return id;
}

static inline uint64_t prop_value(int fd, uint32_t object, uint32_t type, const char *name)
{
	uint64_t value = 0;

	return prop_id(fd, object, type, name, &value) ? value : UINT64_MAX;
}

/* Take the card over and find what belongs to a connector. */
static inline int comp_open(struct comp *c, uint32_t connector, uint32_t crtc)
{
	drmModePlaneResPtr planes;
	drmModeResPtr res;
	int index = -1;

	memset(c, 0, sizeof(*c));
	c->fd = open_card();
	if (c->fd < 0)
		return c->fd;
	if (drmSetClientCap(c->fd, DRM_CLIENT_CAP_UNIVERSAL_PLANES, 1) ||
	    drmSetClientCap(c->fd, DRM_CLIENT_CAP_ATOMIC, 1))
		return -errno;
	c->connector = connector;
	c->crtc = crtc;
	res = drmModeGetResources(c->fd);
	for (int i = 0; i < res->count_crtcs; i++)
		if (res->crtcs[i] == crtc)
			index = i;
	drmModeFreeResources(res);
	planes = drmModeGetPlaneResources(c->fd);
	for (uint32_t i = 0; i < planes->count_planes; i++) {
		drmModePlanePtr plane = drmModeGetPlane(c->fd, planes->planes[i]);

		if (plane->possible_crtcs & (1u << index)) {
			uint64_t type = prop_value(c->fd, plane->plane_id, DRM_MODE_OBJECT_PLANE, "type");

			if (type == DRM_PLANE_TYPE_PRIMARY)
				c->primary = plane->plane_id;
			else if (type == DRM_PLANE_TYPE_CURSOR)
				c->cursor = plane->plane_id;
		}
		drmModeFreePlane(plane);
	}
	drmModeFreePlaneResources(planes);
	return c->primary && c->cursor ? 0 : -ENOENT;
}

static inline void comp_close(struct comp *c)
{
	if (c->fd >= 0)
		close(c->fd);
	c->fd = -1;
}

static inline uint32_t format_cpp(uint32_t format)
{
	switch (format) {
	case DRM_FORMAT_RGB565:
		return 2;
	case DRM_FORMAT_XRGB16161616F:
	case DRM_FORMAT_ARGB16161616F:
	case DRM_FORMAT_XBGR16161616F:
	case DRM_FORMAT_ABGR16161616F:
	case DRM_FORMAT_XRGB16161616:
	case DRM_FORMAT_XBGR16161616:
		return 8;
	default:
		return 4;
	}
}

static inline int buffer_add_fb(int fd, struct buffer *b, uint32_t flags)
{
	uint32_t handles[4] = { b->handle }, pitches[4] = { b->pitch }, offsets[4] = {};
	uint64_t modifiers[4] = { b->modifier };

	if (drmModeAddFB2WithModifiers(fd, b->width, b->height, b->format, handles, pitches,
				       offsets, flags ? modifiers : NULL, &b->fb, flags))
		return -errno;
	return 0;
}

static inline int buffer_new(int fd, struct buffer *b, uint32_t width, uint32_t height,
			     uint32_t format)
{
	uint64_t offset;

	memset(b, 0, sizeof(*b));
	b->width = width;
	b->height = height;
	b->format = format;
	if (drmModeCreateDumbBuffer(fd, width, height, format_cpp(format) * 8, 0, &b->handle,
				    &b->pitch, &b->size))
		return -errno;
	if (drmModeMapDumbBuffer(fd, b->handle, &offset))
		return -errno;
	b->map = mmap(NULL, b->size, PROT_READ | PROT_WRITE, MAP_SHARED, fd, offset);
	if (b->map == MAP_FAILED)
		return -errno;
	return buffer_add_fb(fd, b, 0);
}

static inline void buffer_free(int fd, struct buffer *b)
{
	if (b->fb)
		drmModeRmFB(fd, b->fb);
	if (b->map && b->map != MAP_FAILED)
		munmap(b->map, b->size);
	if (b->handle)
		drmCloseBufferHandle(fd, b->handle);
	memset(b, 0, sizeof(*b));
}

/* A picture that no other seed, position or format has */
static inline uint8_t pattern(uint32_t seed, uint64_t i)
{
	uint32_t x = seed * 2654435761u + (uint32_t)i * 2246822519u;

	return (x ^ x >> 13) >> 7;
}

static inline void buffer_fill(struct buffer *b, uint32_t seed)
{
	for (uint64_t i = 0; i < (uint64_t)b->pitch * b->height; i++)
		((uint8_t *)b->map)[i] = pattern(seed, i);
}

static inline void prop_add(struct comp *c, drmModeAtomicReqPtr req, uint32_t object, uint32_t type,
			    const char *name, uint64_t value)
{
	uint32_t id = prop_id(c->fd, object, type, name, NULL);

	if (!id)
		fprintf(stderr, "# no property %s\n", name);
	drmModeAtomicAddProperty(req, object, id, value);
}

static inline void crtc_add(struct comp *c, drmModeAtomicReqPtr req, const char *name, uint64_t value)
{
	prop_add(c, req, c->crtc, DRM_MODE_OBJECT_CRTC, name, value);
}

static inline void conn_add(struct comp *c, drmModeAtomicReqPtr req, const char *name, uint64_t value)
{
	prop_add(c, req, c->connector, DRM_MODE_OBJECT_CONNECTOR, name, value);
}

static inline void plane_add(struct comp *c, drmModeAtomicReqPtr req, uint32_t plane,
			     const char *name, uint64_t value)
{
	prop_add(c, req, plane, DRM_MODE_OBJECT_PLANE, name, value);
}

static inline void plane_set(struct comp *c, drmModeAtomicReqPtr req, uint32_t plane, uint32_t fb,
			     uint32_t src_x, uint32_t src_y, uint32_t src_w, uint32_t src_h,
			     int32_t x, int32_t y, uint32_t w, uint32_t h)
{
	plane_add(c, req, plane, "FB_ID", fb);
	plane_add(c, req, plane, "CRTC_ID", fb ? c->crtc : 0);
	plane_add(c, req, plane, "SRC_X", (uint64_t)src_x << 16);
	plane_add(c, req, plane, "SRC_Y", (uint64_t)src_y << 16);
	plane_add(c, req, plane, "SRC_W", (uint64_t)src_w << 16);
	plane_add(c, req, plane, "SRC_H", (uint64_t)src_h << 16);
	plane_add(c, req, plane, "CRTC_X", x);
	plane_add(c, req, plane, "CRTC_Y", y);
	plane_add(c, req, plane, "CRTC_W", w);
	plane_add(c, req, plane, "CRTC_H", h);
}

static inline int commit(struct comp *c, drmModeAtomicReqPtr req, uint32_t flags)
{
	int ret = drmModeAtomicCommit(c->fd, req, flags, c);

	return ret < 0 ? -errno : 0;
}

/* Probe the connector as a compositor does after a hotplug event. */
static inline bool comp_probe(struct comp *c)
{
	drmModeConnectorPtr conn = drmModeGetConnector(c->fd, c->connector);
	bool connected = conn && conn->connection == DRM_MODE_CONNECTED;

	if (connected && conn->count_modes) {
		c->mode = conn->modes[0];
		for (int i = 0; i < conn->count_modes; i++)
			if (conn->modes[i].type & DRM_MODE_TYPE_PREFERRED)
				c->mode = conn->modes[i];
	}
	drmModeFreeConnector(conn);
	return connected;
}

static inline drmModeAtomicReqPtr modeset_req(struct comp *c, const struct buffer *b)
{
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();

	if (c->mode_blob)
		drmModeDestroyPropertyBlob(c->fd, c->mode_blob);
	drmModeCreatePropertyBlob(c->fd, &c->mode, sizeof(c->mode), &c->mode_blob);
	conn_add(c, req, "CRTC_ID", c->crtc);
	crtc_add(c, req, "MODE_ID", c->mode_blob);
	crtc_add(c, req, "ACTIVE", 1);
	plane_set(c, req, c->primary, b->fb, 0, 0, c->mode.hdisplay, c->mode.vdisplay, 0, 0,
		  c->mode.hdisplay, c->mode.vdisplay);
	/* Properties outlive whoever set them. */
	plane_add(c, req, c->primary, "rotation", DRM_MODE_ROTATE_0);
	crtc_add(c, req, "VRR_ENABLED", 0);
	crtc_add(c, req, "DEGAMMA_LUT", 0);
	crtc_add(c, req, "CTM", 0);
	crtc_add(c, req, "GAMMA_LUT", 0);
	return req;
}

static inline int comp_modeset(struct comp *c, const struct buffer *b)
{
	drmModeAtomicReqPtr req = modeset_req(c, b);
	int ret = commit(c, req, DRM_MODE_ATOMIC_ALLOW_MODESET);

	drmModeAtomicFree(req);
	return ret;
}

static inline int comp_off(struct comp *c)
{
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	int ret;

	conn_add(c, req, "CRTC_ID", 0);
	crtc_add(c, req, "MODE_ID", 0);
	crtc_add(c, req, "ACTIVE", 0);
	plane_set(c, req, c->primary, 0, 0, 0, 0, 0, 0, 0, 0, 0);
	ret = commit(c, req, DRM_MODE_ATOMIC_ALLOW_MODESET);
	drmModeAtomicFree(req);
	return ret;
}

/* Flip as compositors do: only the framebuffer, not blocking, with an event */
static inline int comp_flip(struct comp *c, uint32_t fb)
{
	static uint32_t fb_prop;
	drmModeAtomicReqPtr req = drmModeAtomicAlloc();
	int ret;

	if (!fb_prop)
		fb_prop = prop_id(c->fd, c->primary, DRM_MODE_OBJECT_PLANE, "FB_ID", NULL);
	drmModeAtomicAddProperty(req, c->primary, fb_prop, fb);
	ret = commit(c, req, DRM_MODE_ATOMIC_NONBLOCK | DRM_MODE_PAGE_FLIP_EVENT);
	drmModeAtomicFree(req);
	return ret;
}

static inline void on_flip(int fd, unsigned int seq, unsigned int sec, unsigned int usec,
			   unsigned int crtc, void *data)
{
	struct comp *c = data;

	(void)fd, (void)crtc;
	c->vblank = seq;
	c->flip_ns = sec * 1000000000ULL + usec * 1000ULL;
	c->flips++;
}

static inline bool comp_wait_flip(struct comp *c, int ms)
{
	drmEventContext context = { .version = 3, .page_flip_handler2 = on_flip };
	unsigned int before = c->flips;

	while (c->flips == before) {
		if (!wait_fd(c->fd, POLLIN, ms))
			return false;
		drmHandleEvent(c->fd, &context);
	}
	return true;
}

/* The consumer */

static inline int control_open(void)
{
	int fd = open(RVD_CONTROL_NODE, O_RDWR | O_CLOEXEC);

	return fd < 0 ? -errno : fd;
}

static inline struct rvd_mode mode(uint32_t width, uint32_t height, uint32_t num, uint32_t den)
{
	return (struct rvd_mode){ .width = width, .height = height, .refresh_num = num,
				  .refresh_den = den };
}

static inline void create_init(struct rvd_create *in, struct rvd_mode *modes, uint32_t count)
{
	memset(in, 0, sizeof(*in));
	in->modes_ptr = PTR(modes);
	in->mode_count = count;
	in->flags = RVD_DISPLAY_CURSOR;
	strcpy(in->name, "test");
}

/* Netlink uevents, as udev and compositors see them */
static inline int uevent_open(void)
{
	struct sockaddr_nl addr = { .nl_family = AF_NETLINK, .nl_groups = 1 };
	int fd = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC | SOCK_NONBLOCK, NETLINK_KOBJECT_UEVENT);
	int size = 1 << 20;

	setsockopt(fd, SOL_SOCKET, SO_RCVBUFFORCE, &size, sizeof(size));
	if (bind(fd, (struct sockaddr *)&addr, sizeof(addr)))
		return -errno;
	return fd;
}

/* The next hotplug event of a connector (0: any), false after ms */
static inline bool uevent_hotplug(int fd, uint32_t connector, int ms)
{
	uint64_t end = now_ns() + ms * 1000000ULL;
	char buf[8192], want[32];

	snprintf(want, sizeof(want), "CONNECTOR=%u", connector);
	for (;;) {
		uint64_t now = now_ns();
		bool hotplug = false, match = !connector;
		ssize_t len;

		len = recv(fd, buf, sizeof(buf) - 1, 0);
		if (len <= 0) {
			if (now >= end || !wait_fd(fd, POLLIN, (end - now) / 1000000 + 1))
				return false;
			continue;
		}
		buf[len] = 0;
		for (char *s = buf; s < buf + len; s += strlen(s) + 1) {
			hotplug |= !strcmp(s, "HOTPLUG=1");
			match |= !strcmp(s, want);
		}
		if (hotplug && match)
			return true;
	}
}

#endif

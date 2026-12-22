/*
 * A moving desktop with a timestamp in its pixels, the Linux counterpart of
 * rust/probes/src/motion_probe.rs. The receiver (rust/tests/moonlight_client.c)
 * reads the stamp back from the decoded picture, which gives the age of what a
 * viewer sees whatever the host under test reports about itself.
 *
 *   motion [--fps N] [--seconds N] [--noise ROWS]
 *
 * Without --fps it draws at every frame callback, as a vsynced game does; with
 * it, at that rate. --noise fills ROWS rows with fresh noise per frame, which
 * no encoder can predict. The stamp is CLOCK_MONOTONIC in nanoseconds, taken
 * just before the commit, so a picture's age starts when the "game" hands it over.
 */
#define _GNU_SOURCE
#include <errno.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/timerfd.h>
#include <time.h>
#include <unistd.h>
#include <wayland-client.h>
#include "xdg-shell-client-protocol.h"

#define BUFFERS 4
#define STRIP_ROWS 128

struct buffer { struct wl_buffer *wl; uint32_t *pixels; int busy; };

static struct wl_compositor *compositor;
static struct wl_shm *shm;
static struct xdg_wm_base *shell;
static struct wl_surface *surface;
static struct buffer buffers[BUFFERS];
static uint32_t *picture; /* twice as wide as the window: scrolling is a copy */
static int width, height, configured, closed, callback_due = 1, noise_rows;
static uint32_t sequence;
static uint64_t skipped, noise = 88172645463325252ull;

static uint64_t now_ns(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1000000000ull + t.tv_nsec; }

static void released(void *data, struct wl_buffer *wl) { (void)wl; ((struct buffer *)data)->busy = 0; }
static const struct wl_buffer_listener buffer_listener = { released };

static void allocate(void)
{
	size_t stride = width * 4u, size = stride * height;
	int fd = memfd_create("motion", MFD_CLOEXEC);
	if (fd < 0 || ftruncate(fd, size * BUFFERS)) { perror("memfd"); exit(1); }
	uint8_t *memory = mmap(NULL, size * BUFFERS, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	if (memory == MAP_FAILED) { perror("mmap"); exit(1); }
	struct wl_shm_pool *pool = wl_shm_create_pool(shm, fd, size * BUFFERS);
	for (int i = 0; i < BUFFERS; i++) {
		buffers[i].pixels = (uint32_t *)(memory + size * i);
		buffers[i].wl = wl_shm_pool_create_buffer(pool, size * i, width, height, stride, WL_SHM_FORMAT_XRGB8888);
		wl_buffer_add_listener(buffers[i].wl, &buffer_listener, &buffers[i]);
	}
	wl_shm_pool_destroy(pool); close(fd);
	/* Textured, coloured and with hard edges, so it costs an encoder something. */
	picture = malloc(stride * 2 * height);
	if (!picture) exit(1);
	for (int y = 0; y < height; y++)
		for (int x = 0; x < width * 2; x++) {
			int u = x % width, edge = ((u / 48) ^ (y / 48)) & 1;
			uint32_t r = 40 + u * 150 / width, g = 40 + y * 150 / height, b = edge ? 170 : 60;
			uint32_t grain = ((u * 2654435761u) ^ (y * 40503u)) >> 28;
			picture[y * width * 2 + x] = (r + grain) << 16 | (g + grain) << 8 | (b + grain);
		}
}

static void bar(uint32_t *pixels, int x, int row, int white)
{
	uint32_t colour = white ? 0xffffff : 0;
	for (int y = 8 + row * 24; y < 32 + row * 24; y++)
		for (int i = x; i < x + 16; i++) pixels[y * width + i] = colour;
}

static void draw(struct wl_callback *(*frame)(struct wl_surface *), const struct wl_callback_listener *listener)
{
	struct buffer *buffer = NULL;
	for (int i = 0; i < BUFFERS && !buffer; i++) if (!buffers[i].busy) buffer = &buffers[i];
	if (!buffer) { skipped++; return; }
	int shift = (sequence * 8) % width;
	for (int y = STRIP_ROWS; y < height; y++) memcpy(buffer->pixels + (size_t)y * width, picture + (size_t)y * width * 2 + shift, width * 4u);
	for (int y = height - noise_rows; y < height; y++)
		for (int x = 0; x + 1 < width; x += 2) {
			noise ^= noise << 13; noise ^= noise >> 7; noise ^= noise << 17;
			buffer->pixels[y * width + x] = noise & 0xffffff; buffer->pixels[y * width + x + 1] = noise >> 32 & 0xffffff;
		}
	for (int y = 0; y < STRIP_ROWS; y++) memset(buffer->pixels + (size_t)y * width, 0x40, width * 4u);
	uint64_t stamp = now_ns();
	uint32_t words[4] = { ++sequence, (uint32_t)stamp, (uint32_t)(stamp >> 32), 0xB17E2212 };
	for (int row = 0; row < 4; row++) {
		bar(buffer->pixels, 4, row, 0); bar(buffer->pixels, 28, row, 1);
		for (int bit = 0; bit < 32; bit++) bar(buffer->pixels, 64 + bit * 16, row, words[row] >> bit & 1);
	}
	buffer->busy = 1;
	if (listener) { callback_due = 0; wl_callback_add_listener(frame(surface), listener, NULL); }
	wl_surface_attach(surface, buffer->wl, 0, 0);
	wl_surface_damage_buffer(surface, 0, 0, width, height);
	wl_surface_commit(surface);
}

static void frame_done(void *d, struct wl_callback *callback, uint32_t t) { (void)d; (void)t; wl_callback_destroy(callback); callback_due = 1; }
static const struct wl_callback_listener frame_listener = { frame_done };
static void surface_configure(void *d, struct xdg_surface *s, uint32_t serial) { (void)d; xdg_surface_ack_configure(s, serial); configured = 1; }
static const struct xdg_surface_listener surface_listener = { surface_configure };
static void toplevel_configure(void *d, struct xdg_toplevel *t, int32_t w, int32_t h, struct wl_array *s)
{ (void)d; (void)t; (void)s; if (w > 0 && h > 0 && !buffers[0].wl) { width = w; height = h; } }
static void toplevel_close(void *d, struct xdg_toplevel *t) { (void)d; (void)t; closed = 1; }
static void toplevel_bounds(void *d, struct xdg_toplevel *t, int32_t w, int32_t h) { (void)d; (void)t; (void)w; (void)h; }
static void toplevel_caps(void *d, struct xdg_toplevel *t, struct wl_array *c) { (void)d; (void)t; (void)c; }
static const struct xdg_toplevel_listener toplevel_listener = { toplevel_configure, toplevel_close, toplevel_bounds, toplevel_caps };
/* sway answers a fullscreen request with 0x0 until the window has a buffer; the output's mode is the size. */
static int output_width, output_height;
static void output_geometry(void *d, struct wl_output *o, int32_t x, int32_t y, int32_t pw, int32_t ph, int32_t sub, const char *make, const char *model, int32_t t)
{ (void)d; (void)o; (void)x; (void)y; (void)pw; (void)ph; (void)sub; (void)make; (void)model; (void)t; }
static void output_mode(void *d, struct wl_output *o, uint32_t flags, int32_t w, int32_t h, int32_t r)
{ (void)d; (void)o; (void)r; if (flags & WL_OUTPUT_MODE_CURRENT && !output_width) { output_width = w; output_height = h; } }
static const struct wl_output_listener output_listener = { .geometry = output_geometry, .mode = output_mode };
static void ping(void *d, struct xdg_wm_base *b, uint32_t serial) { (void)d; xdg_wm_base_pong(b, serial); }
static const struct xdg_wm_base_listener shell_listener = { ping };
static void global(void *d, struct wl_registry *r, uint32_t name, const char *interface, uint32_t version)
{
	(void)d; (void)version;
	if (!strcmp(interface, "wl_compositor")) compositor = wl_registry_bind(r, name, &wl_compositor_interface, 4);
	else if (!strcmp(interface, "wl_shm")) shm = wl_registry_bind(r, name, &wl_shm_interface, 1);
	else if (!strcmp(interface, "wl_output")) wl_output_add_listener(wl_registry_bind(r, name, &wl_output_interface, 1), &output_listener, NULL);
	else if (!strcmp(interface, "xdg_wm_base")) { shell = wl_registry_bind(r, name, &xdg_wm_base_interface, 1); xdg_wm_base_add_listener(shell, &shell_listener, NULL); }
}
static void global_remove(void *d, struct wl_registry *r, uint32_t name) { (void)d; (void)r; (void)name; }
static const struct wl_registry_listener registry_listener = { global, global_remove };

int main(int argc, char **argv)
{
	double fps = 0, seconds = 0;
	for (int i = 1; i + 1 < argc; i += 2) {
		if (!strcmp(argv[i], "--fps")) fps = atof(argv[i + 1]);
		else if (!strcmp(argv[i], "--seconds")) seconds = atof(argv[i + 1]);
		else if (!strcmp(argv[i], "--noise")) noise_rows = atoi(argv[i + 1]);
		else { fprintf(stderr, "unknown option %s\n", argv[i]); return 2; }
	}
	struct wl_display *display = wl_display_connect(NULL);
	if (!display) { fprintf(stderr, "no Wayland display\n"); return 1; }
	wl_registry_add_listener(wl_display_get_registry(display), &registry_listener, NULL);
	wl_display_roundtrip(display);
	if (!compositor || !shm || !shell) { fprintf(stderr, "the compositor lacks a needed interface\n"); return 1; }
	surface = wl_compositor_create_surface(compositor);
	struct xdg_surface *xdg = xdg_wm_base_get_xdg_surface(shell, surface);
	xdg_surface_add_listener(xdg, &surface_listener, NULL);
	struct xdg_toplevel *toplevel = xdg_surface_get_toplevel(xdg);
	xdg_toplevel_add_listener(toplevel, &toplevel_listener, NULL);
	xdg_toplevel_set_app_id(toplevel, "rubylight-motion"); xdg_toplevel_set_title(toplevel, "Rubylight motion"); xdg_toplevel_set_fullscreen(toplevel, NULL);
	wl_surface_commit(surface);
	while (!configured && wl_display_dispatch(display) >= 0);
	wl_display_roundtrip(display);
	if (!width || !height) { width = output_width; height = output_height; }
	if (width < 640 || height < STRIP_ROWS) { fprintf(stderr, "the window is %dx%d; it needs at least 640x%d\n", width, height, STRIP_ROWS); return 1; }
	if (noise_rows > height - STRIP_ROWS) noise_rows = height - STRIP_ROWS;
	allocate();
	int timer = timerfd_create(CLOCK_MONOTONIC, TFD_CLOEXEC);
	uint64_t started = now_ns(), next = started;
	while (!closed && (!seconds || now_ns() - started < seconds * 1e9)) {
		if (fps <= 0) { if (callback_due) draw(wl_surface_frame, &frame_listener); }
		else if (now_ns() >= next) {
			draw(NULL, NULL);
			do next = started + (uint64_t)((uint64_t)((next - started) * fps / 1e9 + 1.5) * 1e9 / fps); while (next < now_ns());
			struct itimerspec at = { .it_value = { next / 1000000000ull, next % 1000000000ull } };
			timerfd_settime(timer, TFD_TIMER_ABSTIME, &at, NULL);
		}
		while (wl_display_prepare_read(display)) wl_display_dispatch_pending(display);
		wl_display_flush(display);
		struct pollfd fds[2] = { { wl_display_get_fd(display), POLLIN, 0 }, { timer, POLLIN, 0 } };
		if (poll(fds, 2, 1000) < 0 && errno != EINTR) { perror("poll"); return 1; }
		if (fds[0].revents & POLLIN) { if (wl_display_read_events(display) < 0) break; } else wl_display_cancel_read(display);
		if (fds[1].revents & POLLIN) { uint64_t count; (void)!read(timer, &count, sizeof count); }
		if (wl_display_dispatch_pending(display) < 0) break;
	}
	printf("drew %u pictures in %.2f s, %llu skipped for want of a buffer\n", sequence, (now_ns() - started) / 1e9, (unsigned long long)skipped);
	return 0;
}

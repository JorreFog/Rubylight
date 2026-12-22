// SPDX-License-Identifier: GPL-2.0-only
/*
 * Latency and throughput of the Rubylight virtual display driver, with a minimal
 * compositor in this process. Needs root and no compositor running on the driver.
 *
 *   rvd-bench [-n cycles] [-s seconds] [section...]
 *
 * Sections: onoff, warm, frames, pressure, vblank, copy. Every table begins with
 * the cost of a trivial system call on the same machine, to judge the rest by.
 */
#include "comp.h"

#include <pthread.h>
#include <sched.h>
#include <sys/syscall.h>
#include <sys/utsname.h>

#define die(what) do { \
	fprintf(stderr, "%s:%d: %s: %s\n", __func__, __LINE__, what, strerror(errno)); \
	exit(1); \
} while (0)
#define MUST(cond) do { if (!(cond)) die(#cond); } while (0)

struct series {
	const char *name;
	uint64_t *v;
	size_t n, room;
};

static int control;
static unsigned int cycles = 500;
static double seconds = 4;

static void add(struct series *s, uint64_t v)
{
	if (s->n == s->room) {
		s->room = s->room ? s->room * 2 : 1024;
		s->v = realloc(s->v, s->room * sizeof(*s->v));
		MUST(s->v);
	}
	s->v[s->n++] = v;
}

static int cmp(const void *a, const void *b)
{
	uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;

	return x < y ? -1 : x > y;
}

static void header(const char *title)
{
	printf("\n%-44s %7s %9s %9s %9s %9s  us\n", title, "n", "p50", "p95", "p99", "max");
}

static void print(struct series *s)
{
	if (s->n) {
		qsort(s->v, s->n, sizeof(*s->v), cmp);
#define AT(q) (s->v[(size_t)((s->n - 1) * (q) + 0.5)] / 1e3)
		printf("  %-42s %7zu %9.2f %9.2f %9.2f %9.2f\n", s->name, s->n, AT(0.5), AT(0.95),
		       AT(0.99), AT(1.0));
	}
	fflush(stdout);
	free(s->v);
	s->v = NULL;
	s->n = s->room = 0;
}

static void baseline(void)
{
	struct series null = { "getppid(), for comparison" }, info = { "RVD_IOC_INFO" };

	for (int i = 0; i < 2000; i++) {
		struct rvd_info in = {};
		uint64_t t = now_ns();

		syscall(SYS_getppid);
		add(&null, now_ns() - t);
		t = now_ns();
		MUST(!ioctl(control, RVD_IOC_INFO, &in));
		add(&info, now_ns() - t);
	}
	print(&null);
	print(&info);
}

struct lit {
	struct rvd_create in;
	int fd;
	struct comp c;
	struct buffer b[3];
};

static int plug(struct rvd_create *in, uint32_t w, uint32_t h, uint32_t hz, uint32_t flags)
{
	struct rvd_mode m = mode(w, h, hz, 1);

	create_init(in, &m, 1);
	in->flags = flags;
	memcpy(in->identity, "rvd-bench client", RVD_IDENTITY_LEN);
	MUST(!ioctl(control, RVD_IOC_CREATE, in));
	return in->fd;
}

static void light(struct lit *l, uint32_t w, uint32_t h, uint32_t hz)
{
	memset(l, 0, sizeof(*l));
	l->fd = plug(&l->in, w, h, hz, RVD_DISPLAY_CURSOR);
	MUST(!comp_open(&l->c, l->in.connector_id, l->in.crtc_id));
	MUST(comp_probe(&l->c));
	for (unsigned int i = 0; i < ARRAY_LEN(l->b); i++) {
		MUST(!buffer_new(l->c.fd, &l->b[i], w, h, DRM_FORMAT_XRGB8888));
		buffer_fill(&l->b[i], i + 1);
	}
	MUST(!comp_modeset(&l->c, &l->b[0]));
}

static void dark(struct lit *l)
{
	for (unsigned int i = 0; i < ARRAY_LEN(l->b); i++)
		buffer_free(l->c.fd, &l->b[i]);
	comp_close(&l->c);
	close(l->fd);
}

static struct rvd_stats stats(int fd)
{
	struct rvd_stats st = {};

	MUST(!ioctl(fd, RVD_IOC_STATS, &st));
	return st;
}

static int acquire(int fd, struct rvd_acquire *a)
{
	memset(a, 0, sizeof(*a));
	return ioctl(fd, RVD_IOC_ACQUIRE, a);
}

static void release(int fd, struct rvd_acquire *a)
{
	struct rvd_release r = { .frame_id = a->frame_id, .fence_fd = -1 };

	if (a->fence_fd >= 0)
		close(a->fence_fd);
	MUST(!ioctl(fd, RVD_IOC_RELEASE, &r));
}

/* Turning displays on and off with a compositor that reacts at once */
static void onoff(void)
{
	struct series on = { "plug in: RVD_IOC_CREATE" }, off = { "unplug: RVD_IOC_DESTROY" },
		      closing = { "unplug: close()" }, event = { "on to uevent received" },
		      probed = { "on to connector probed" }, got = { "on to first frame ready" },
		      set = { "on to mode set complete" };
	uint64_t start = now_ns();
	int uevents = uevent_open();
	struct buffer b;
	struct comp c = {};

	header("On and off, 1920x1080@120");
	baseline();
	for (unsigned int i = 0; i < cycles; i++) {
		struct rvd_create in;
		struct rvd_acquire a;
		uint64_t t = now_ns();
		int fd = plug(&in, 1920, 1080, 120, RVD_DISPLAY_CURSOR);

		add(&on, now_ns() - t);
		MUST(uevent_hotplug(uevents, in.connector_id, 1000));
		add(&event, now_ns() - t);
		if (!i) {
			MUST(!comp_open(&c, in.connector_id, in.crtc_id));
			MUST(!buffer_new(c.fd, &b, 1920, 1080, DRM_FORMAT_XRGB8888));
			buffer_fill(&b, 1);
		}
		MUST(c.connector == in.connector_id);
		MUST(comp_probe(&c));
		if (i)
			add(&probed, now_ns() - t);
		MUST(!comp_modeset(&c, &b));
		if (i)
			add(&set, now_ns() - t);
		MUST(wait_fd(fd, POLLIN, 1000) & POLLIN);
		MUST(!acquire(fd, &a));
		if (i)
			add(&got, a.publish_ns - t);
		release(fd, &a);

		t = now_ns();
		if (i % 2) {
			MUST(!ioctl(fd, RVD_IOC_DESTROY));
			add(&off, now_ns() - t);
			close(fd);
		} else {
			close(fd);
			add(&closing, now_ns() - t);
		}
		MUST(uevent_hotplug(uevents, in.connector_id, 1000));
		MUST(!comp_probe(&c));
		MUST(!comp_off(&c));
	}
	print(&on);
	print(&off);
	print(&closing);
	print(&event);
	print(&probed);
	print(&got);
	print(&set);
	printf("  %u cycles in %.1f s, same connector every time\n", cycles, (now_ns() - start) / 1e9);
	buffer_free(c.fd, &b);
	comp_close(&c);
	close(uevents);
}

/* Off and on again with the monitor staying plugged in */
static void warm(void)
{
	struct series off = { "into standby" }, on = { "out of standby" },
		      got = { "out of standby to next frame acquired" };
	struct lit l;

	header("Warm standby, 1920x1080@120");
	baseline();
	light(&l, 1920, 1080, 120);
	comp_flip(&l.c, l.b[1].fb);
	comp_wait_flip(&l.c, 1000);
	for (unsigned int i = 0; i < cycles / 5; i++) {
		struct rvd_configure conf = { .mask = RVD_CONFIGURE_FLAGS,
					      .flags = RVD_DISPLAY_CURSOR | RVD_DISPLAY_STANDBY };
		struct rvd_acquire a;
		uint64_t t;

		while (!acquire(l.fd, &a))
			release(l.fd, &a);
		t = now_ns();
		MUST(!ioctl(l.fd, RVD_IOC_CONFIGURE, &conf));
		add(&off, now_ns() - t);
		MUST(!comp_flip(&l.c, l.b[i % 3].fb));
		sleep_ms(20);
		conf.flags = RVD_DISPLAY_CURSOR;
		t = now_ns();
		MUST(!ioctl(l.fd, RVD_IOC_CONFIGURE, &conf));
		add(&on, now_ns() - t);
		MUST(wait_fd(l.fd, POLLIN, 1000) & POLLIN);
		MUST(!acquire(l.fd, &a));
		add(&got, now_ns() - t);
		release(l.fd, &a);
		MUST(comp_wait_flip(&l.c, 1000));
	}
	print(&off);
	print(&on);
	print(&got);
	dark(&l);
}

struct consumer {
	int fd;
	uint64_t hold_ns;
	bool stop;
	struct series ready, wake, total, acq, rel;
	uint64_t frames, dropped, overruns;
};

static void *consume(void *arg)
{
	struct sched_param rt = { .sched_priority = 10 };
	struct consumer *c = arg;

	pthread_setschedparam(pthread_self(), SCHED_FIFO, &rt);
	while (!__atomic_load_n(&c->stop, __ATOMIC_RELAXED)) {
		struct rvd_release r = { .fence_fd = -1 };
		struct rvd_acquire a;
		uint64_t woke, t;

		if (!(wait_fd(c->fd, POLLIN, 100) & POLLIN))
			continue;
		woke = now_ns();
		if (acquire(c->fd, &a))
			continue;
		t = now_ns();
		add(&c->ready, a.publish_ns - a.commit_ns);
		add(&c->wake, woke > a.publish_ns ? woke - a.publish_ns : 0);
		add(&c->acq, t - woke);
		add(&c->total, t - a.commit_ns);
		c->frames++;
		c->dropped += a.dropped;
		if (a.fence_fd >= 0)
			close(a.fence_fd);
		if (c->hold_ns) {
			struct timespec ts = { 0, c->hold_ns };

			nanosleep(&ts, NULL);
		}
		r.frame_id = a.frame_id;
		t = now_ns();
		MUST(!ioctl(c->fd, RVD_IOC_RELEASE, &r));
		add(&c->rel, now_ns() - t);
		c->overruns += r.status & RVD_RELEASE_OVERRUN;
	}
	return NULL;
}

static double flip_for(struct lit *l, struct series *cost, double secs)
{
	uint64_t start = now_ns(), end = start + secs * 1e9;
	unsigned int n = 0;

	while (now_ns() < end) {
		uint64_t t = now_ns();

		MUST(!comp_flip(&l->c, l->b[++n % 3].fb));
		if (cost)
			add(cost, now_ns() - t);
		MUST(comp_wait_flip(&l->c, 1000));
	}
	return n / ((now_ns() - start) / 1e9);
}

/* From the compositor's commit to the frame in the consumer's hands */
static void frames(void)
{
	static const uint32_t rates[] = { 60, 120, 240, 480, 1000 };

	for (unsigned int i = 0; i < ARRAY_LEN(rates); i++) {
		struct series cost = { "atomic commit, seen by the compositor" };
		struct consumer c = {
			.ready = { "commit to frame ready" }, .wake = { "frame ready to consumer awake" },
			.acq = { "RVD_IOC_ACQUIRE" }, .total = { "commit to frame acquired" },
			.rel = { "RVD_IOC_RELEASE" },
		};
		struct rvd_stats st;
		char title[64];
		pthread_t thread;
		struct lit l;
		double fps;

		snprintf(title, sizeof(title), "Frames, 1920x1080@%u", rates[i]);
		header(title);
		if (!i)
			baseline();
		light(&l, 1920, 1080, rates[i]);
		c.fd = l.fd;
		pthread_create(&thread, NULL, consume, &c);
		fps = flip_for(&l, &cost, seconds);
		c.stop = true;
		pthread_join(thread, NULL);
		st = stats(l.fd);
		print(&cost);
		print(&c.ready);
		print(&c.wake);
		print(&c.acq);
		print(&c.rel);
		print(&c.total);
		printf("  %.1f flips/s; %llu frames acquired, %llu dropped; %llu of %llu vblanks missed, late %.1f us on average\n",
		       fps, (unsigned long long)c.frames, (unsigned long long)c.dropped,
		       (unsigned long long)st.vblanks_missed, (unsigned long long)st.vblanks,
		       st.vblanks ? st.vblank_late_sum_ns / 1e3 / st.vblanks : 0);
		dark(&l);
	}
}

/* A slow or absent consumer must not slow the compositor */
static void pressure(void)
{
	static const struct {
		const char *name;
		int hold_ms;
	} cases[] = { { "nobody acquires", -1 }, { "prompt consumer", 0 },
		      { "every frame held 5 ms", 5 }, { "every frame held 50 ms", 50 } };

	printf("\nCompositor's flip rate at 120 Hz, by consumer\n");
	for (unsigned int i = 0; i < ARRAY_LEN(cases); i++) {
		struct consumer c = {};
		pthread_t thread;
		struct lit l;
		double fps;

		light(&l, 1920, 1080, 120);
		c.fd = l.fd;
		c.hold_ns = cases[i].hold_ms > 0 ? cases[i].hold_ms * 1000000ULL : 0;
		if (cases[i].hold_ms >= 0)
			pthread_create(&thread, NULL, consume, &c);
		fps = flip_for(&l, NULL, seconds);
		c.stop = true;
		if (cases[i].hold_ms >= 0)
			pthread_join(thread, NULL);
		printf("  %-24s %6.1f flips/s, %llu acquired, %llu dropped, %llu overrun\n", cases[i].name,
		       fps, (unsigned long long)c.frames, (unsigned long long)c.dropped,
		       (unsigned long long)c.overruns);
		fflush(stdout);
		free(c.ready.v), free(c.wake.v), free(c.total.v), free(c.acq.v), free(c.rel.v);
		dark(&l);
	}
}

/* The vblank clock against CLOCK_MONOTONIC, from flip event timestamps */
static void vblank(void)
{
	static const uint32_t rates[][2] = { { 60, 1 },	  { 60000, 1001 }, { 120000, 1001 }, { 144, 1 },
					     { 240, 1 },  { 480, 1 },	   { 1000, 1 } };

	printf("\nVblank clock over %.0f s\n  %10s %14s %12s %10s %12s %12s\n", seconds, "asked", "measured",
	       "error ppm", "missed", "late avg us", "late max us");
	for (unsigned int i = 0; i < ARRAY_LEN(rates); i++) {
		struct rvd_mode m = mode(1280, 720, rates[i][0], rates[i][1]);
		double want = (double)rates[i][0] / rates[i][1], got;
		struct rvd_create in;
		struct rvd_stats st;
		uint64_t t0, n0;
		struct buffer b[2];
		struct comp c;
		int fd;

		create_init(&in, &m, 1);
		MUST(!ioctl(control, RVD_IOC_CREATE, &in));
		fd = in.fd;
		MUST(!comp_open(&c, in.connector_id, in.crtc_id) && comp_probe(&c));
		for (int j = 0; j < 2; j++)
			MUST(!buffer_new(c.fd, &b[j], 1280, 720, DRM_FORMAT_XRGB8888));
		MUST(!comp_modeset(&c, &b[0]));
		MUST(!comp_flip(&c, b[1].fb) && comp_wait_flip(&c, 1000));
		t0 = c.flip_ns;
		n0 = c.vblank;
		for (uint64_t j = 0, end = now_ns() + seconds * 1e9; now_ns() < end; j++)
			MUST(!comp_flip(&c, b[j % 2].fb) && comp_wait_flip(&c, 1000));
		got = (uint32_t)(c.vblank - n0) * 1e9 / (c.flip_ns - t0);
		st = stats(fd);
		printf("  %10.3f %14.6f %12.3f %10llu %12.1f %12.1f\n", want, got, (got / want - 1) * 1e6,
		       (unsigned long long)st.vblanks_missed, st.vblank_late_sum_ns / 1e3 / st.vblanks,
		       st.vblank_late_max_ns / 1e3);
		fflush(stdout);
		buffer_free(c.fd, &b[0]);
		buffer_free(c.fd, &b[1]);
		comp_close(&c);
		close(fd);
	}
}

/* Reading frames with the CPU, what a software encoder pays */
static void copy(void)
{
	static const uint32_t sizes[][2] = { { 1920, 1080 }, { 2560, 1440 }, { 3840, 2160 } };

	header("CPU copy of one frame");
	for (unsigned int i = 0; i < ARRAY_LEN(sizes); i++) {
		uint32_t w = sizes[i][0], h = sizes[i][1];
		struct series frame = {}, plain = { "  same size, ordinary memory" };
		struct rvd_acquire a;
		struct lit l;
		char name[48];
		size_t size;
		void *map, *to, *from;

		snprintf(name, sizeof(name), "%ux%u, %.1f MB through the DMA-BUF", w, h, w * h * 4 / 1e6);
		frame.name = name;
		light(&l, w, h, 60);
		memset(&a, 0, sizeof(a));
		a.flags = RVD_ACQUIRE_EXPORT;
		MUST(wait_fd(l.fd, POLLIN, 1000));
		MUST(!ioctl(l.fd, RVD_IOC_ACQUIRE, &a));
		size = (size_t)a.pitches[0] * h;
		map = mmap(NULL, size, PROT_READ, MAP_SHARED, a.fds[0], 0);
		to = malloc(size);
		from = malloc(size);
		MUST(map != MAP_FAILED && to && from);
		memcpy(to, map, size);
		memcpy(from, map, size);
		for (int j = 0; j < 50; j++) {
			uint64_t t = now_ns();

			memcpy(to, map, size);
			asm volatile("" : : "r"(to) : "memory");
			add(&frame, now_ns() - t);
			t = now_ns();
			memcpy(to, from, size);
			asm volatile("" : : "r"(to) : "memory");
			add(&plain, now_ns() - t);
		}
		print(&frame);
		print(&plain);
		munmap(map, size);
		close(a.fds[0]);
		release(l.fd, &a);
		free(to);
		free(from);
		dark(&l);
	}
}

int main(int argc, char **argv)
{
	static const struct {
		const char *name;
		void (*run)(void);
	} sections[] = { { "onoff", onoff },	   { "warm", warm },	 { "frames", frames },
			 { "pressure", pressure }, { "vblank", vblank }, { "copy", copy } };
	struct utsname u;
	int opt;

	while ((opt = getopt(argc, argv, "n:s:")) != -1) {
		if (opt == 'n')
			cycles = atoi(optarg);
		else if (opt == 's')
			seconds = atof(optarg);
		else
			return 2;
	}
	control = control_open();
	if (control < 0) {
		fprintf(stderr, "%s: %s\n", RVD_CONTROL_NODE, strerror(-control));
		return 1;
	}
	cache_props = true;
	uname(&u);
	printf("Linux %s, %ld CPUs%s\n", u.release, sysconf(_SC_NPROCESSORS_ONLN),
	       getenv("RVD_BENCH_NOTE") ?: "");
	for (unsigned int i = 0; i < ARRAY_LEN(sections); i++) {
		bool wanted = optind == argc;

		for (int j = optind; j < argc; j++)
			wanted |= !strcmp(argv[j], sections[i].name);
		if (wanted)
			sections[i].run();
	}
	return 0;
}

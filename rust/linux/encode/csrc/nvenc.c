#include <dlfcn.h>
#include <pthread.h>
#include <stdint.h>
#include <string.h>
#include "nvenc.h"

/* The interface 12.2 of the driver. 13 has the same layout as far as it is used here. */
#define API 12u
#define API_MINOR 2u
#define STRUCT(version) (API | API_MINOR << 24 | (version) << 16 | 7u << 28)
/* The functions up to the one that changes the encoder, in the driver's order */
#define FUNCTIONS 33
#define RECONFIGURE (FUNCTIONS - 1)

typedef void function(void);
typedef int32_t reconfigure(void *encoder, void *change);

struct table {
	uint32_t version, reserved;
	function *functions[318];
};
/* What comes before the flags is the encoder's whole configuration. */
struct change {
	uint32_t version, reserved;
	uint8_t configuration[1800];
	uint32_t flags;
	uint32_t reserved2;
};
#define RESET 1u
#define KEYFRAME 2u
_Static_assert(sizeof(struct table) == 2552, "NV_ENCODE_API_FUNCTION_LIST");
_Static_assert(sizeof(struct change) == 1816, "NV_ENC_RECONFIGURE_PARAMS");

static struct table driver;
static int known;
static pthread_once_t once = PTHREAD_ONCE_INIT;
static __thread int keeps;

static void load(void)
{
	int32_t (*create)(struct table *);
	void *library = dlopen("libnvidia-encode.so.1", RTLD_NOW);

	if (!library) return;
	*(void **)&create = dlsym(library, "NvEncodeAPICreateInstance");
	driver.version = STRUCT(2u);
	known = create && !create(&driver);
	for (int i = 0; i < FUNCTIONS; i++) known = known && driver.functions[i];
}

/* 12.2 or 13, and the second version of the structure */
static int understood(uint32_t version)
{
	uint32_t major = version & 0xff, minor = version >> 24 & 0xf;

	return ((major == 12 && minor == 2) || major == 13) && (version >> 16 & 0xff) == 2;
}

static int32_t change_rate(void *encoder, void *change)
{
	struct change *c = change;

	if (keeps && understood(c->version)) c->flags &= ~(RESET | KEYFRAME);
	return ((reconfigure *)driver.functions[RECONFIGURE])(encoder, change);
}

int rl_nvenc_follow(void *options, size_t size)
{
	const size_t length = sizeof(driver.functions[0]) * FUNCTIONS;
	unsigned char *bytes = options;
	function *ours = (function *)change_rate;

	pthread_once(&once, load);
	if (!known || !options) return 0;
	/* Only the whole run of the driver's own functions will do. The version is right in front of it. */
	for (size_t at = offsetof(struct table, functions); at + length <= size; at += sizeof(void *)) {
		uint32_t version;

		if (memcmp(bytes + at, driver.functions, length)) continue;
		memcpy(&version, bytes + at - offsetof(struct table, functions), sizeof(version));
		if (!understood(version)) return 0;
		memcpy(bytes + at + RECONFIGURE * sizeof(ours), &ours, sizeof(ours));
		return 1;
	}
	return 0;
}

void rl_nvenc_keep(int keep)
{
	keeps = keep;
}

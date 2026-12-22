#pragma once
#include <stdbool.h>
#include <stdint.h>

// Finds the pictures that a window sends again between two of its frames. Wine does so for a
// Vulkan game's window: the same pixels, 3 to 4 ms after a frame of a game at 120 fps.
#define EARLY_GAPS 7
struct early {
	uint64_t last, gaps[EARLY_GAPS], suspect;
	uint32_t count, trust, recent;
	bool even;
};
// Whether the picture drawn at `at` should wait for the next one, and until when.
bool rl_early(struct early *e, uint64_t at, uint64_t *until);
// No picture followed the one that waited: it was one of the game's own.
void rl_early_shown(struct early *e, uint64_t at);

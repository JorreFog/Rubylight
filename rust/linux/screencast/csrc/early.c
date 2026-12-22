#include "early.h"

// Of the last 32 pictures. More than this is a game that draws faster than before.
#define MOST 6
// So many times in a row the next frame must have come when it was due without the extra one.
#define TRUST 2

static uint64_t usual(const struct early *e)
{
	uint64_t sorted[EARLY_GAPS];
	for (int i = 0; i < EARLY_GAPS; i++) {
		int at = i;
		for (; at > 0 && sorted[at - 1] > e->gaps[i]; at--) sorted[at] = sorted[at - 1];
		sorted[at] = e->gaps[i];
	}
	return sorted[EARLY_GAPS / 2];
}
static bool about(uint64_t gap, uint64_t usual)
{
	return gap * 4 >= usual * 3 && gap * 4 <= usual * 5;
}
static void counts(struct early *e, uint64_t at, uint64_t usual)
{
	uint64_t gap = at - e->last;
	e->even = usual && about(gap, usual);
	e->gaps[e->count++ % EARLY_GAPS] = gap;
	e->last = at;
	e->recent <<= 1;
}
bool rl_early(struct early *e, uint64_t at, uint64_t *until)
{
	if (!e->last || at <= e->last) {
		*e = (struct early){ .last = at };
		return false;
	}
	uint64_t gap = at - e->last, normal = e->count >= EARLY_GAPS ? usual(e) : 0;
	// Not a whole half: desktops give the time in milliseconds.
	bool soon = normal && gap * 8 < normal * 5;
	if (soon && e->even) {
		bool waits = e->trust >= TRUST && __builtin_popcount(e->recent) < MOST;
		if (!e->suspect) e->suspect = e->last;
		if (waits) {
			e->recent = e->recent << 1 | 1;
			*until = e->last + normal * 3 / 2;
			return true;
		}
	} else if (e->suspect) {
		if (!about(at - e->suspect, normal)) e->trust = 0;
		else if (e->trust < TRUST) e->trust++;
		// The extra picture was let through: count from the frame before it.
		if (e->trust) e->last = e->suspect;
		e->suspect = 0;
	}
	counts(e, at, normal);
	return false;
}
void rl_early_shown(struct early *e, uint64_t at)
{
	e->trust = 0;
	e->suspect = 0;
	if (at > e->last) counts(e, at, 0);
}

// SPDX-License-Identifier: GPL-2.0-only
/*
 * The vblank timer.
 *
 * Vblanks lie on a grid with a period kept in 2^-32 ns, so 60000/1001 Hz stays
 * exact over days, and a late timer never moves the grid: missed vblanks are
 * counted and the next one is due where it always was. While nobody waits for
 * vblanks the timer is off, and count and time are computed from the grid.
 *
 * The consumer can move the grid (phase) and trim its rate; both reach the
 * compositor through ordinary vblank timestamps.
 */
#include <linux/math64.h>

#include <drm/drm_vblank.h>

#include "rvd_drv.h"

/* n periods as whole nanoseconds and a 32-bit fraction */
static u64 periods(u64 period, u32 n, u32 *frac)
{
	*frac = (u32)(period * n);
	return mul_u64_u32_shr(period, n, 32);
}

static void grid_advance(struct rvd_vblank *v, u32 n)
{
	u32 frac;
	u64 ns = periods(v->period, n, &frac);

	v->grid_frac += frac;
	v->grid_ns += ns + (v->grid_frac < frac);
}

/* Vblanks due between the grid point and now */
static u32 grid_elapsed(const struct rvd_vblank *v, u64 now)
{
	if (now <= v->grid_ns)
		return 0;
	return min_t(u64, mul_u64_u64_div_u64(now - v->grid_ns, 1ULL << 32, v->period),
		     U32_MAX);
}

/* Vblanks from one timer expiry to the next */
static u32 timer_step(const struct rvd_vblank *v)
{
	u64 ns = v->period >> 32;

	if (!v->standby || ns >= RVD_STANDBY_NS)
		return 1;
	return div64_u64(RVD_STANDBY_NS, ns);
}

static void set_wake(struct rvd_vblank *v)
{
	u32 frac;
	u64 ns;

	if (v->vrr) {
		v->wake_ns = v->tick_ns + (v->standby ? RVD_STANDBY_NS : v->vrr_ns);
	} else {
		ns = periods(v->period, timer_step(v), &frac);
		/* Round up, so that the vblank is due when the timer fires. */
		v->wake_ns = v->grid_ns + ns + 1;
	}
	if (v->ticking)
		hrtimer_start(&v->timer, ns_to_ktime(v->wake_ns), HRTIMER_MODE_ABS);
}

static void set_period(struct rvd_vblank *v)
{
	u64 trim = mul_u64_u64_div_u64(v->nominal, abs(v->rate_ppb), NSEC_PER_SEC);

	/* A higher rate is a shorter period; the second-order error is under 25 ppm. */
	v->period = v->rate_ppb > 0 ? v->nominal - trim : v->nominal + trim;
}

/* Bring count and grid up to date after the timer was off. */
static void catch_up(struct rvd_vblank *v, u64 now)
{
	u32 n;

	if (v->vrr) {
		if (now > v->tick_ns && now - v->tick_ns > v->vrr_ns) {
			v->count += div64_u64(now - v->tick_ns, v->vrr_ns);
			v->tick_ns = now;
			v->grid_ns = now;
		}
		return;
	}
	n = grid_elapsed(v, now);
	if (n) {
		grid_advance(v, n);
		v->count += n;
		v->tick_ns = v->grid_ns;
	}
}

static enum hrtimer_restart vblank_timer(struct hrtimer *timer)
{
	struct rvd_slot *slot = container_of(timer, struct rvd_slot, vblank.timer);
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;
	u64 now, late;
	u32 n, step, count;
	s64 slew;

	spin_lock_irqsave(&v->lock, flags);
	now = ktime_get_ns();
	if (!v->ticking || now < v->wake_ns) {
		/* Stopped or moved while this callback was on its way. */
		if (v->ticking && !hrtimer_is_queued(&v->timer))
			hrtimer_start(&v->timer, ns_to_ktime(v->wake_ns), HRTIMER_MODE_ABS);
		spin_unlock_irqrestore(&v->lock, flags);
		return HRTIMER_NORESTART;
	}

	if (v->vrr) {
		late = now - v->wake_ns;
		v->tick_ns = v->wake_ns;
		v->grid_ns = v->tick_ns;
		v->grid_frac = 0;
		v->count++;
	} else {
		step = timer_step(v);
		n = max(grid_elapsed(v, now), 1U);
		grid_advance(v, n);
		late = now > v->grid_ns ? now - v->grid_ns : 0;
		v->tick_ns = v->grid_ns;
		v->count += n;
		if (n > step)
			v->missed += n - step;
		if (v->slew) {
			slew = clamp_t(s64, v->slew, -(s64)v->max_slew, v->max_slew);
			v->slew -= slew;
			v->grid_ns += slew;
		}
	}
	v->ticks++;
	v->late_sum += late;
	v->late_max = max(v->late_max, late);
	count = v->count;
	set_wake(v);
	spin_unlock_irqrestore(&v->lock, flags);

	drm_crtc_handle_vblank(&slot->crtc);
	if (rvd_flip_vblank(slot, count))
		rvd_display_vblank(slot);
	rvd_crc_vblank(slot, count);
	return HRTIMER_NORESTART;
}

void rvd_vblank_init(struct rvd_slot *slot)
{
	spin_lock_init(&slot->vblank.lock);
	hrtimer_setup(&slot->vblank.timer, vblank_timer, CLOCK_MONOTONIC, HRTIMER_MODE_ABS);
	slot->vblank.nominal = div_u64(NSEC_PER_SEC, 60) << 32;
	slot->vblank.period = slot->vblank.nominal;
	slot->vblank.vrr_ns = NSEC_PER_SEC / 20;
}

/* Move the grid onto the anchor's, to its last vblank up to now. */
static void align(struct rvd_vblank *v, u64 now)
{
	u64 period = v->period >> 32;

	v->grid_ns = v->anchor_ns;
	v->grid_frac = 0;
	if (v->grid_ns > now)
		v->grid_ns -= (div64_u64(v->grid_ns - now, period) + 1) * period;
	/* One step covers 2^32 periods, 49 days at 1000 Hz. */
	while (now - v->grid_ns > period)
		grid_advance(v, max(grid_elapsed(v, now), 1U));
}

/* The CRTC was switched on. Vblanks start with the first drm_crtc_vblank_get(). */
void rvd_vblank_start(struct rvd_slot *slot, u32 refresh_num, u32 refresh_den)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;
	u64 now;

	spin_lock_irqsave(&v->lock, flags);
	now = ktime_get_ns();
	v->refresh_num = refresh_num;
	v->refresh_den = refresh_den;
	v->nominal = mul_u64_u64_div_u64((u64)NSEC_PER_SEC << 32, refresh_den, refresh_num);
	set_period(v);
	v->slew = 0;
	v->max_slew = (v->period >> 32) / 64;
	v->on = true;
	if (v->anchored) {
		align(v, now);
	} else {
		v->grid_ns = now;
		v->grid_frac = 0;
	}
	v->tick_ns = v->grid_ns;
	v->count++;
	spin_unlock_irqrestore(&v->lock, flags);
}

/* The CRTC was switched off, after drm_crtc_vblank_off(). */
void rvd_vblank_stop(struct rvd_slot *slot)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;

	spin_lock_irqsave(&v->lock, flags);
	v->on = false;
	v->ticking = false;
	spin_unlock_irqrestore(&v->lock, flags);
	hrtimer_cancel(&v->timer);
}

/* A new display starts with a phase and statistics of its own. */
void rvd_vblank_reset(struct rvd_slot *slot)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;

	spin_lock_irqsave(&v->lock, flags);
	v->anchored = false;
	v->rate_ppb = 0;
	v->slew = 0;
	set_period(v);
	v->ticks = 0;
	v->missed = 0;
	v->late_sum = 0;
	v->late_max = 0;
	spin_unlock_irqrestore(&v->lock, flags);
}

void rvd_vblank_config(struct rvd_slot *slot, bool vrr, u32 vrr_min_mhz, bool standby)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;
	u64 now;

	spin_lock_irqsave(&v->lock, flags);
	now = ktime_get_ns();
	v->vrr_ns = vrr_min_mhz ? div_u64(1000ULL * NSEC_PER_SEC, vrr_min_mhz) :
				  3 * (v->period >> 32);
	v->vrr_ns = max(v->vrr_ns, v->period >> 32);
	if (v->on && (v->vrr != vrr || v->standby != standby)) {
		catch_up(v, now);
		v->vrr = vrr;
		v->standby = standby;
		/* Out of standby the next vblank is at most a period away. */
		set_wake(v);
	}
	v->vrr = vrr;
	v->standby = standby;
	spin_unlock_irqrestore(&v->lock, flags);
}

/* With VRR a flip ends the current refresh as soon as the fastest rate allows. */
void rvd_vblank_flip_pending(struct rvd_slot *slot)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;
	u64 earliest;

	spin_lock_irqsave(&v->lock, flags);
	if (v->vrr && !v->standby && v->ticking) {
		earliest = max(v->tick_ns + (v->period >> 32), ktime_get_ns());
		if (earliest < v->wake_ns) {
			v->wake_ns = earliest;
			hrtimer_start(&v->timer, ns_to_ktime(earliest), HRTIMER_MODE_ABS);
		}
	}
	spin_unlock_irqrestore(&v->lock, flags);
}

/* When a flip committed now will be shown */
u64 rvd_vblank_next(struct rvd_slot *slot)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;
	u64 now, next = 0;
	u32 frac;

	spin_lock_irqsave(&v->lock, flags);
	now = ktime_get_ns();
	if (v->on && v->vrr) {
		next = max(v->tick_ns + (v->period >> 32), now);
	} else if (v->on && v->standby && v->ticking) {
		next = v->wake_ns;
	} else if (v->on) {
		next = v->grid_ns + periods(v->period, grid_elapsed(v, now) + 1, &frac);
	}
	spin_unlock_irqrestore(&v->lock, flags);
	return next;
}

int rvd_vblank_phase(struct rvd_slot *slot, struct rvd_phase *phase)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;
	u32 frac;
	u64 now;

	spin_lock_irqsave(&v->lock, flags);
	now = ktime_get_ns();
	if (v->on && !v->ticking)
		catch_up(v, now);
	if (phase->flags & RVD_PHASE_SET) {
		s64 period = v->period >> 32;

		if (phase->flags & RVD_PHASE_RATE) {
			v->rate_ppb = phase->rate_ppb;
			set_period(v);
		}
		v->max_slew = clamp_t(u64, phase->max_slew_ns ?: period / 64, 1, period / 4);
		if (phase->flags & RVD_PHASE_ANCHOR) {
			v->anchored = true;
			v->anchor_ns = phase->anchor_ns;
			if (v->on) {
				struct rvd_vblank want = *v;

				align(&want, v->grid_ns);
				/* The nearer of the wanted vblanks around the grid point */
				v->slew = (s64)(want.grid_ns - v->grid_ns);
				if (v->slew < -period / 2)
					v->slew += period;
				else if (v->slew > period / 2)
					v->slew -= period;
			}
		}
		if (phase->flags & RVD_PHASE_SHIFT) {
			v->slew += phase->shift_ns;
			v->anchor_ns += phase->shift_ns;
		}
		if (v->on)
			set_wake(v);
	}
	phase->last_vblank_ns = v->on ? v->tick_ns : 0;
	phase->next_vblank_ns = !v->on ? 0 : v->vrr ? v->wake_ns :
		v->grid_ns + periods(v->period, timer_step(v), &frac);
	phase->vblank_count = v->count;
	phase->period_ps = v->on ? mul_u64_u32_shr(v->period, 1000, 32) : 0;
	phase->pending_ns = v->slew;
	spin_unlock_irqrestore(&v->lock, flags);
	return 0;
}

int rvd_enable_vblank(struct drm_crtc *crtc)
{
	struct rvd_vblank *v = &crtc_to_slot(crtc)->vblank;
	unsigned long flags;

	spin_lock_irqsave(&v->lock, flags);
	if (v->on && !v->ticking) {
		catch_up(v, ktime_get_ns());
		v->ticking = true;
		set_wake(v);
	}
	spin_unlock_irqrestore(&v->lock, flags);
	return 0;
}

void rvd_disable_vblank(struct drm_crtc *crtc)
{
	struct rvd_vblank *v = &crtc_to_slot(crtc)->vblank;
	unsigned long flags;

	spin_lock_irqsave(&v->lock, flags);
	v->ticking = false;
	/* A callback that runs already waits for DRM's locks, which we hold. */
	hrtimer_try_to_cancel(&v->timer);
	spin_unlock_irqrestore(&v->lock, flags);
}

static void peek(struct rvd_slot *slot, u32 *count, u64 *time)
{
	struct rvd_vblank *v = &slot->vblank;
	unsigned long flags;

	spin_lock_irqsave(&v->lock, flags);
	if (v->on && !v->ticking)
		catch_up(v, ktime_get_ns());
	*count = v->count;
	*time = v->tick_ns;
	spin_unlock_irqrestore(&v->lock, flags);
}

u32 rvd_get_vblank_counter(struct drm_crtc *crtc)
{
	u32 count;
	u64 time;

	peek(crtc_to_slot(crtc), &count, &time);
	return count;
}

bool rvd_get_vblank_timestamp(struct drm_crtc *crtc, int *max_error,
			      ktime_t *time, bool in_irq)
{
	u32 count;
	u64 ns;

	peek(crtc_to_slot(crtc), &count, &ns);
	*time = ns_to_ktime(ns);
	*max_error = 0;
	return true;
}

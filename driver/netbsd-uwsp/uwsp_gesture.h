/*
 * uwsp_gesture.h - finger tracking for Apple Wellspring trackpads, no kernel dependencies so it
 * can be tested on any host (see uwsp_test.c).
 *
 * Input: one frame per USB report, the contacts in it (x, y in device units, y growing downwards).
 * Output: what to tell wsmouse(4): pointer motion, scroll, buttons held, and one-shot "pulse"
 * buttons for taps and gestures.
 *
 *   1 finger          pointer
 *   2 fingers         scroll (dz vertical, dw horizontal), "natural": content follows the fingers
 *   3 / 4 fingers     swipe up/down/left/right, 4 fingers also pinch / spread: pulse buttons
 *   taps              1 finger = left, 2 = right, 3 = middle (quick touch, hardly any movement)
 *   physical click    left; with two fingers side by side, right. A thumb pressing well away from
 *                     the other finger is a left click.
 *   while it is held  every finger drags: the one that moves most leads, no scroll and no swipes
 *
 * Button numbers (wsmouse is 0 based): 0 left, 1 middle, 2 right, then the gestures:
 *   8..11  three-finger swipe  left right up down      12..15  four-finger swipe  left right up down
 *   16 four-finger pinch (fingers together)            17 four-finger spread (fingers apart)
 */
#ifndef UWSP_GESTURE_H
#define UWSP_GESTURE_H

#ifdef _KERNEL
#include <sys/param.h>
#include <sys/systm.h>
#else
#include <stdint.h>
#include <string.h>
#endif

#define UWSP_MAXC 16

enum {
	UWSP_BTN_LEFT = 0, UWSP_BTN_MIDDLE = 1, UWSP_BTN_RIGHT = 2,
	UWSP_BTN_SWIPE3_LEFT = 8, UWSP_BTN_SWIPE3_RIGHT, UWSP_BTN_SWIPE3_UP, UWSP_BTN_SWIPE3_DOWN,
	UWSP_BTN_SWIPE4_LEFT = 12, UWSP_BTN_SWIPE4_RIGHT, UWSP_BTN_SWIPE4_UP, UWSP_BTN_SWIPE4_DOWN,
	UWSP_BTN_PINCH = 16, UWSP_BTN_SPREAD = 17
};

/* Tunables, in device units (about 100 per millimetre on the Air's pad) and milliseconds. */
#define UWSP_TAP_MS		200
#define UWSP_TAP_SLOP		450	/* centroid travel allowed in a tap */
#define UWSP_SCROLL_STEP	140	/* travel per scroll line */
#define UWSP_SWIPE_DIST		1900	/* travel that makes a swipe */
#define UWSP_PINCH_PERMILLE	300	/* spread change (30%) that makes a pinch */
#define UWSP_SETTLE_FRAMES	2	/* frames of silence after the finger count changes */
#define UWSP_THUMB_DX		3800	/* two contacts further apart than this are finger + thumb */
#define UWSP_THUMB_DY		2200

struct uwsp_contact { int x, y; };

struct uwsp_out {
	int dx, dy;		/* wsmouse convention: dy positive = up */
	int dz, dw;		/* wsmouse: dz positive = scroll down */
	unsigned buttons;	/* held buttons, bit n = button n */
	unsigned pulses;	/* buttons to press and release once */
};

struct uwsp_state {
	int n, prev_n;
	int cx, cy, spread;		/* this frame */
	int pcx, pcy;			/* previous frame (valid when settle == 0) */
	int settle;
	/* touch session: from the first finger down to the last one up */
	int active, max_n, fired;
	uint32_t t_start;
	long travel;			/* centroid path length, for tap detection */
	int sx, sy;			/* accumulated centroid motion since the count last changed */
	int spread0;			/* spread when the count last changed */
	int rem_x, rem_y;		/* sub-unit pointer remainders */
	int acc_z, acc_w;		/* scroll accumulators */
	int click;			/* physical button held */
	int click_n;			/* finger count when it went down */
	int click_right;		/* it went down as a right click */
	struct uwsp_contact pc[UWSP_MAXC];	/* previous frame's contacts */
};

static inline void
uwsp_init(struct uwsp_state *s)
{
	memset(s, 0, sizeof(*s));
}

static inline int
uwsp_abs(int v)
{
	return v < 0 ? -v : v;
}

/* Pointer gain: base 0.16, up to 0.48 for fast movement. Returns 1/1000 units. */
static inline int
uwsp_gain(int speed)
{
	int g = 160 + (speed > 40 ? (speed - 40) * 4 : 0);
	return g > 480 ? 480 : g;
}

/* Finger travel to pointer motion. */
static inline void
uwsp_point(struct uwsp_state *s, struct uwsp_out *o, int dx, int dy)
{
	int g = uwsp_gain(uwsp_abs(dx) + uwsp_abs(dy));
	int vx = dx * g + s->rem_x, vy = dy * g + s->rem_y;

	o->dx = vx / 1000;
	o->dy = -(vy / 1000);
	s->rem_x = vx % 1000;
	s->rem_y = vy % 1000;
}

/*
 * The travel of the finger that moved most since the previous frame (same finger count). The
 * contacts carry no identity, so each one is compared with the nearest previous contact.
 */
static inline void
uwsp_lead(const struct uwsp_state *s, const struct uwsp_contact *c, int n, int *dx, int *dy)
{
	int i, j, most = -1;

	for (i = 0; i < n; i++) {
		int bx = 0, by = 0, best = -1;

		for (j = 0; j < n; j++) {
			int ex = c[i].x - s->pc[j].x, ey = c[i].y - s->pc[j].y;
			int d = uwsp_abs(ex) + uwsp_abs(ey);

			if (best < 0 || d < best) {
				best = d;
				bx = ex;
				by = ey;
			}
		}
		if (best > most) {
			most = best;
			*dx = bx;
			*dy = by;
		}
	}
}

/*
 * One frame. `c`/`n`: contacts; `click`: integrated physical button; `now_ms`: any monotonic ms.
 * Fills `o`; returns non-zero when there is anything to report.
 */
static inline int
uwsp_frame(struct uwsp_state *s, const struct uwsp_contact *c, int n, int click, uint32_t now_ms,
    struct uwsp_out *o)
{
	int i, sx = 0, sy = 0, spread = 0, dx = 0, dy = 0, any = 0;

	memset(o, 0, sizeof(*o));
	if (n > UWSP_MAXC)
		n = UWSP_MAXC;

	for (i = 0; i < n; i++) {
		sx += c[i].x;
		sy += c[i].y;
	}
	if (n > 0) {
		sx /= n;
		sy /= n;
		for (i = 0; i < n; i++) {
			int ex = uwsp_abs(c[i].x - sx), ey = uwsp_abs(c[i].y - sy);
			spread += ex > ey ? ex + ey / 2 : ey + ex / 2;
		}
		spread /= n;
	}
	s->prev_n = s->n;
	s->n = n;

	/* A touch session starts with the first finger. */
	if (n > 0 && !s->active) {
		s->active = 1;
		s->max_n = 0;
		s->fired = 0;
		s->t_start = now_ms;
		s->travel = 0;
		s->settle = UWSP_SETTLE_FRAMES;
		s->rem_x = s->rem_y = s->acc_z = s->acc_w = 0;
	}
	if (n > s->max_n)
		s->max_n = n;

	/* The finger count changed: the centroid jumps, so start measuring afresh. */
	if (n != s->prev_n && n > 0) {
		s->settle = UWSP_SETTLE_FRAMES;
		s->sx = s->sy = 0;
		s->spread0 = spread;
		s->acc_z = s->acc_w = 0;
	}

	/* Physical click: latch which button it is at the moment it goes down. */
	if (click && !s->click) {
		s->click_n = n;
		s->click_right = n > 2 || (n == 2 && uwsp_abs(c[0].x - c[1].x) <= UWSP_THUMB_DX &&
		    uwsp_abs(c[0].y - c[1].y) <= UWSP_THUMB_DY);
	}
	/* Let go with fingers still down: scrolls and swipes start from here. */
	if (!click && s->click) {
		s->sx = s->sy = s->acc_z = s->acc_w = 0;
		s->spread0 = spread;
	}
	s->click = click;
	if (click)
		o->buttons |= 1u << (s->click_right ? UWSP_BTN_RIGHT : UWSP_BTN_LEFT);

	if (n > 0 && s->settle > 0) {
		s->settle--;
		s->pcx = sx;
		s->pcy = sy;
		s->spread0 = spread;
	} else if (n > 0) {
		dx = sx - s->pcx;
		dy = sy - s->pcy;
		s->pcx = sx;
		s->pcy = sy;
		s->travel += uwsp_abs(dx) + uwsp_abs(dy);
		s->sx += dx;
		s->sy += dy;

		if (click) {
			uwsp_lead(s, c, n, &dx, &dy);
			uwsp_point(s, o, dx, dy);
		} else if (n == 1 && !s->fired) {
			uwsp_point(s, o, dx, dy);
		} else if (n == 2) {
			/*
			 * Natural scrolling: the content follows the fingers. Fingers up -> the page moves
			 * up -> wsmouse "scroll down" (dz > 0); fingers right -> dw < 0 (scroll left).
			 */
			s->acc_z += -dy;
			s->acc_w += -dx;
			o->dz = s->acc_z / UWSP_SCROLL_STEP;
			o->dw = s->acc_w / UWSP_SCROLL_STEP;
			s->acc_z -= o->dz * UWSP_SCROLL_STEP;
			s->acc_w -= o->dw * UWSP_SCROLL_STEP;
			any |= o->dz || o->dw;
		} else if (n >= 3 && !s->fired) {
			int base = n >= 4 ? UWSP_BTN_SWIPE4_LEFT : UWSP_BTN_SWIPE3_LEFT;
			int ax = uwsp_abs(s->sx), ay = uwsp_abs(s->sy);

			if (n >= 4 && s->spread0 > 0) {
				int change = (spread - s->spread0) * 1000 / s->spread0;
				if (change <= -UWSP_PINCH_PERMILLE && ax < UWSP_SWIPE_DIST && ay < UWSP_SWIPE_DIST) {
					o->pulses |= 1u << UWSP_BTN_PINCH;
					s->fired = 1;
				} else if (change >= UWSP_PINCH_PERMILLE && ax < UWSP_SWIPE_DIST && ay < UWSP_SWIPE_DIST) {
					o->pulses |= 1u << UWSP_BTN_SPREAD;
					s->fired = 1;
				}
			}
			if (!s->fired && (ax >= UWSP_SWIPE_DIST || ay >= UWSP_SWIPE_DIST)) {
				if (ax >= ay)
					o->pulses |= 1u << (base + (s->sx > 0 ? 1 : 0));
				else
					o->pulses |= 1u << (base + (s->sy < 0 ? 2 : 3));
				s->fired = 1;
			}
		}
	}

	for (i = 0; i < n; i++)
		s->pc[i] = c[i];

	/* All fingers up: was it a tap? */
	if (n == 0 && s->active) {
		if (!s->fired && !click && s->click_n == 0 && s->max_n >= 1 && s->max_n <= 3 &&
		    (uint32_t)(now_ms - s->t_start) <= UWSP_TAP_MS && s->travel <= UWSP_TAP_SLOP) {
			o->pulses |= 1u << (s->max_n == 1 ? UWSP_BTN_LEFT : s->max_n == 2 ? UWSP_BTN_RIGHT : UWSP_BTN_MIDDLE);
		}
		s->active = 0;
		s->click_n = 0;
		s->settle = 0;
	}
	/* A click during the session cancels the tap. */
	if (click)
		s->travel = UWSP_TAP_SLOP + 1;

	return any || o->pulses || o->buttons != 0 || o->dx || o->dy;
}

#endif

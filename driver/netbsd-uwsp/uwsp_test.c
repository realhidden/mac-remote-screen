/* Host test for uwsp_gesture.h:  cc -Wall -o /tmp/uwsp_test uwsp_test.c && /tmp/uwsp_test */
#include <stdio.h>
#include <stdlib.h>
#include "uwsp_gesture.h"

static int fails;
#define CHECK(c, ...) do { if (!(c)) { printf("FAIL %s:%d ", __FILE__, __LINE__); printf(__VA_ARGS__); printf("\n"); fails++; } } while (0)

struct sum { long dx, dy, dz, dw; unsigned pulses, buttons; };

static void
run(struct uwsp_state *s, struct sum *t, int n, int x0, int y0, int dx, int dy, int frames, uint32_t *now, int click)
{
	struct uwsp_contact c[4];
	struct uwsp_out o;
	int f, i;

	for (f = 0; f < frames; f++) {
		for (i = 0; i < n; i++) {
			c[i].x = x0 + i * 800 + dx * f;
			c[i].y = y0 + (i % 2) * 300 + dy * f;
		}
		*now += 10;
		uwsp_frame(s, c, n, click, *now, &o);
		t->dx += o.dx; t->dy += o.dy; t->dz += o.dz; t->dw += o.dw;
		t->pulses |= o.pulses; t->buttons |= o.buttons;
	}
}

static void
lift(struct uwsp_state *s, struct sum *t, uint32_t *now)
{
	struct uwsp_out o;
	*now += 10;
	uwsp_frame(s, NULL, 0, 0, *now, &o);
	t->pulses |= o.pulses;
}

int
main(void)
{
	struct uwsp_state s;
	struct sum t;
	uint32_t now = 1000;

	/* one finger right and down: pointer, no scroll, no pulses */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 1, 3000, 3000, 100, 50, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.dx > 150 && t.dx < 900, "dx %ld", t.dx);
	CHECK(t.dy < 0, "wsmouse dy is up-positive, finger moved down: %ld", t.dy);
	CHECK(t.dz == 0 && t.dw == 0 && t.pulses == 0, "stray output");

	/* small slow motion is not lost to rounding */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 1, 3000, 3000, 7, 0, 60, &now, 0); lift(&s, &t, &now);
	CHECK(t.dx > 40, "slow motion dx %ld", t.dx);

	/* two fingers up: scroll down lines (natural), two fingers right: dw negative */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 2, 3000, 5000, 0, -100, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.dz > 5 && t.dw == 0 && t.dx == 0, "scroll up: dz %ld dw %ld dx %ld", t.dz, t.dw, t.dx);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 2, 3000, 5000, 100, 0, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.dw < -5 && t.dz == 0, "scroll right: dw %ld dz %ld", t.dw, t.dz);

	/* taps */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 1, 3000, 3000, 0, 0, 5, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_LEFT, "1-finger tap -> left, got %x", t.pulses);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 2, 3000, 3000, 0, 0, 5, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_RIGHT, "2-finger tap -> right, got %x", t.pulses);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 3, 3000, 3000, 0, 0, 5, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_MIDDLE, "3-finger tap -> middle, got %x", t.pulses);
	/* a long touch is not a tap */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 1, 3000, 3000, 0, 0, 40, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 0, "long touch tapped: %x", t.pulses);
	/* a drag is not a tap */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 1, 3000, 3000, 100, 0, 8, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 0, "drag tapped: %x", t.pulses);

	/* three-finger swipes */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 3, 3000, 5000, 0, -200, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_SWIPE3_UP, "3 up, got %x", t.pulses);
	CHECK(t.dx == 0 && t.dy == 0 && t.dz == 0, "swipe moved the pointer");
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 3, 3000, 2000, 0, 200, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_SWIPE3_DOWN, "3 down, got %x", t.pulses);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 3, 1000, 3000, 250, 0, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_SWIPE3_RIGHT, "3 right, got %x", t.pulses);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 3, 6000, 3000, -250, 0, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_SWIPE3_LEFT, "3 left, got %x", t.pulses);
	/* four fingers */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 4, 1000, 3000, 250, 0, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_SWIPE4_RIGHT, "4 right, got %x", t.pulses);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 4, 3000, 5000, 0, -200, 20, &now, 0); lift(&s, &t, &now);
	CHECK(t.pulses == 1u << UWSP_BTN_SWIPE4_UP, "4 up, got %x", t.pulses);
	/* one swipe fires once however long the fingers keep moving */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	{ struct uwsp_out o; struct uwsp_contact c[3]; int f, i, fired = 0;
	  for (f = 0; f < 60; f++) { for (i = 0; i < 3; i++) { c[i].x = 1000 + i * 800 + 250 * f; c[i].y = 3000; }
	    now += 10; uwsp_frame(&s, c, 3, 0, now, &o); fired += o.pulses != 0; }
	  CHECK(fired == 1, "swipe fired %d times", fired); }

	/* pinch and spread with four fingers: contacts converge / diverge around a fixed centre */
	{ struct uwsp_out o; struct uwsp_contact c[4]; int f, i, got = 0, pin = 0, spr = 0;
	  static const int ox[4] = {-1, 1, -1, 1}, oy[4] = {-1, -1, 1, 1};
	  uwsp_init(&s);
	  for (f = 0; f < 30; f++) { int r = 1500 - f * 40; for (i = 0; i < 4; i++) { c[i].x = 5000 + ox[i] * r; c[i].y = 3000 + oy[i] * r; }
	    now += 10; uwsp_frame(&s, c, 4, 0, now, &o); pin += !!(o.pulses & (1u << UWSP_BTN_PINCH)); got |= o.pulses; }
	  now += 10; uwsp_frame(&s, NULL, 0, 0, now, &o);
	  CHECK(pin == 1 && got == 1u << UWSP_BTN_PINCH, "pinch %d got %x", pin, got);
	  uwsp_init(&s); got = 0;
	  for (f = 0; f < 30; f++) { int r = 600 + f * 40; for (i = 0; i < 4; i++) { c[i].x = 5000 + ox[i] * r; c[i].y = 3000 + oy[i] * r; }
	    now += 10; uwsp_frame(&s, c, 4, 0, now, &o); spr += !!(o.pulses & (1u << UWSP_BTN_SPREAD)); got |= o.pulses; }
	  CHECK(spr == 1 && got == 1u << UWSP_BTN_SPREAD, "spread %d got %x", spr, got); }

	/* physical click: one finger = left, two = right; no tap on release */
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 1, 3000, 3000, 0, 0, 3, &now, 0); run(&s, &t, 1, 3000, 3000, 0, 0, 5, &now, 1); run(&s, &t, 1, 3000, 3000, 0, 0, 2, &now, 0); lift(&s, &t, &now);
	CHECK(t.buttons == 1u << UWSP_BTN_LEFT && t.pulses == 0, "click: buttons %x pulses %x", t.buttons, t.pulses);
	uwsp_init(&s); memset(&t, 0, sizeof t);
	run(&s, &t, 2, 3000, 3000, 0, 0, 3, &now, 0); run(&s, &t, 2, 3000, 3000, 0, 0, 5, &now, 1); lift(&s, &t, &now);
	CHECK(t.buttons == 1u << UWSP_BTN_RIGHT, "2-finger click: buttons %x", t.buttons);

	/* pressed and dragged: a finger alone, a finger with the thumb pressing (thumb first, finger
	 * first, contacts swapping places in the report), and two fingers side by side */
	{ struct uwsp_out o; struct uwsp_contact c[4]; int k, f, i;
	  for (k = 0; k < 6; k++) {
	    int n = k == 0 ? 1 : k == 5 ? 4 : 2, right = k == 4 || k == 5, swipes = 0;
	    long one = 0;
	    uwsp_init(&s); memset(&t, 0, sizeof t);
	    c[0].x = 3000; c[0].y = 3000;
	    c[1].x = k == 4 || k == 5 ? 3900 : 3200; c[1].y = k == 4 || k == 5 ? 3100 : 6300;
	    c[2].x = 4800; c[2].y = 3000; c[3].x = 5700; c[3].y = 3100;
	    if (k == 1)		/* thumb first */
	      for (f = 0; f < 5; f++) { now += 10; uwsp_frame(&s, &c[1], 1, 1, now, &o); }
	    else
	      for (f = 0; f < 5; f++) { now += 10; uwsp_frame(&s, c, n, 0, now, &o); }
	    for (f = 0; f < 40; f++) {
	      struct uwsp_contact r[4];
	      for (i = 0; i < n; i++) if (i == 0 || right) c[i].x += 60;
	      memcpy(r, c, sizeof r);
	      if (k == 3 && f % 2) { r[0] = c[1]; r[1] = c[0]; }
	      now += 10; uwsp_frame(&s, r, n, 1, now, &o);
	      t.dx += o.dx; t.dz += o.dz; t.dw += o.dw; t.buttons |= o.buttons; swipes += o.pulses != 0;
	      one += o.dx > 40 || o.dx < 0; }
	    CHECK(t.dx > 450 && t.dx < 700 && !one, "drag %d: pointer %ld, %ld jumps", k, t.dx, one);
	    CHECK(t.dz == 0 && t.dw == 0 && !swipes, "drag %d scrolled or swiped", k);
	    CHECK(t.buttons == 1u << (right ? UWSP_BTN_RIGHT : UWSP_BTN_LEFT), "drag %d: buttons %x", k, t.buttons);
	    /* let go, fingers still there: nothing left over from the drag */
	    for (f = 0; f < 5; f++) { now += 10; uwsp_frame(&s, c, n, 0, now, &o);
	      CHECK(!o.buttons && !o.pulses && !o.dz && !o.dw && uwsp_abs(o.dx) < 2, "drag %d: leftovers", k); }
	    lift(&s, &t, &now);
	    CHECK(t.pulses == 0, "drag %d ended in a tap", k);
	  } }

	/* finger count change does not make the pointer jump */
	{ struct uwsp_out o; struct uwsp_contact c[2]; int big = 0;
	  uwsp_init(&s);
	  for (int f = 0; f < 10; f++) { c[0].x = 3000; c[0].y = 3000; now += 10; uwsp_frame(&s, c, 1, 0, now, &o); }
	  for (int f = 0; f < 5; f++) { c[0].x = 3000; c[0].y = 3000; c[1].x = 3600; c[1].y = 3000; now += 10; uwsp_frame(&s, c, 2, 0, now, &o); big |= uwsp_abs(o.dx) > 3 || uwsp_abs(o.dy) > 3 || o.dz || o.dw; }
	  CHECK(!big, "jump when a second finger lands"); }

	printf(fails ? "%d FAILED\n" : "all passed\n", fails);
	return fails != 0;
}

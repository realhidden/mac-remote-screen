/*
 * The 11g rate choice against made-up links, and against the ladder it
 * replaces: cc -O2 -Wall -o /tmp/rate11g tests/rate11g.c && /tmp/rate11g
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../bwn_rate11g.h"

static const unsigned char rates[8] = { 12, 18, 24, 36, 48, 72, 96, 108 };
static unsigned int seed;

static double
rnd(void)
{
	seed = seed * 1103515245 + 12345;
	return ((seed >> 16) & 0x7fff) / 32768.0;
}

/* The ladder of bwn_rate.c, as it was in use for 11g. */
struct old { unsigned int idx, wn, wsum, good, need, quiet, pen; };

static void
old_done(struct old *s, unsigned int tries)
{
	unsigned int avg;

	s->wsum += tries;
	s->wn++;
	if (s->quiet > 0) {
		s->quiet--;
		if (s->wsum * 16 < 24 * 48)
			return;
		s->quiet = 0;
	}
	if (s->wn < 48 && s->wsum * 16 < 24 * 48)
		return;
	avg = s->wsum * 16 / s->wn;
	s->wn = s->wsum = 0;
	if (avg >= 24) {
		s->good = 0;
		if (s->idx == 0)
			return;
		s->idx--;
		if (s->pen < 3)
			s->pen++;
		s->need = 2 << s->pen;
		s->quiet = 16;
	} else if (avg <= 19) {
		if (++s->good < s->need)
			return;
		s->good = 0;
		if (s->idx == 7)
			return;
		s->idx++;
		if (s->pen > 0)
			s->pen--;
		s->need = 2 << s->pen;
		s->quiet = 32;
	} else
		s->good = 0;
}

/* Success per try of a long and of a short frame at each rate. */
struct link { const char *name; double lng[8], sht[8]; unsigned int from, to; };

/* us of air per delivered long frame, and the rate most long frames took */
static double
run(const struct link *l, int new, int frames, unsigned int *most, double *lost)
{
	struct bwn_11g s;
	struct old o = { .idx = 4, .need = 2 };
	double air = 0;
	int f, got = 0, sent = 0, hist[8] = { 0 };
	unsigned int i, t;

	memset(&s, 0, sizeof(s));
	s.n = 8;
	memcpy(s.rate, rates, 8);
	bwn_11g_reset(&s, 48);
	for (f = 0; f < frames; f++) {
		int isl = f % 2;	/* data and TCP acknowledgements, mixed */
		int ok = 0;

		i = new ? bwn_11g_pick(&s, isl ? 1400 : 100) : o.idx;
		for (t = 1; ; t++) {
			air += (isl ? 22400 : 1600) / rates[i] + 150;
			if (rnd() < (isl ? l->lng : l->sht)[i]) {
				ok = 1;
				break;
			}
			if (t == 7)
				break;
		}
		if (isl)
			hist[i]++, sent++, got += ok;
		t = ok ? t : 8;
		if (new)
			bwn_11g_done(&s, rates[i], t);
		else
			old_done(&o, t);
	}
	for (*most = 0, i = 1; i < 8; i++)
		if (hist[i] > hist[*most])
			*most = i;
	*lost = 100.0 * (sent - got) / sent;
	return air / got;
}

/*
 * A quiet link, a burst of interference, quiet again: how many long frames
 * until the rate is back at 24 Mb/s for good. The worst of 200 bursts.
 */
static int
recovery(const struct link *quiet, const struct link *burst)
{
	struct bwn_11g s;
	int run, f, worst = 0;
	unsigned int i, t;

	for (run = 0; run < 200; run++) {
		int back = 0;

		memset(&s, 0, sizeof(s));
		s.n = 8;
		memcpy(s.rate, rates, 8);
		bwn_11g_reset(&s, 48);
		for (f = 0; f < 24000; f++) {
			int isl = f % 2;
			const struct link *l = f >= 4000 && f < 8000 ?
			    burst : quiet;

			i = bwn_11g_pick(&s, isl ? 1400 : 100);
			for (t = 1; t < 8; t++)
				if (rnd() < (isl ? l->lng : l->sht)[i])
					break;
			bwn_11g_done(&s, rates[i], t);
			if (f >= 8000 && rates[s.idx] < 36)
				back = (f - 8000) / 2;
		}
		if (back > worst)
			worst = back;
	}
	return worst;
}

int
main(int argc, char **argv)
{
	static const struct link links[] = {
		{ "clean", { 1, 1, 1, 1, 1, .99, .98, .97 },
		    { 1, 1, 1, 1, 1, 1, 1, 1 }, 96, 108 },
		{ "collisions, 36 up dead (MacBookPro9,2)",
		    { .72, .72, .72, .72, .72, .3, 0, 0 },
		    { .72, .72, .72, .72, .72, .68, .6, .5 }, 48, 48 },
		{ "the same, quiet channel",
		    { 1, 1, 1, 1, 1, .3, 0, 0 },
		    { 1, 1, 1, 1, 1, 1, 1, .9 }, 48, 48 },
		{ "interference", { .35, .36, .37, .38, .38, .1, 0, 0 },
		    { .5, .5, .5, .5, .5, .3, .1, 0 }, 36, 48 },
		{ "weak", { .8, .5, .2, .02, 0, 0, 0, 0 },
		    { .9, .7, .4, .1, 0, 0, 0, 0 }, 12, 18 },
		{ "dead above 6", { .95, .1, 0, 0, 0, 0, 0, 0 },
		    { .97, .3, .1, 0, 0, 0, 0, 0 }, 12, 12 },
	};
	unsigned int i, m0, m1;
	int bad = 0;

	seed = argc > 1 ? atoi(argv[1]) : 1;

	for (i = 0; i < sizeof(links) / sizeof(links[0]); i++) {
		double l0, l1;
		double a0 = run(&links[i], 0, 20000, &m0, &l0);
		double a1 = run(&links[i], 1, 20000, &m1, &l1);
		int ok = rates[m1] >= links[i].from && rates[m1] <= links[i].to &&
		    a1 <= a0 * 1.1;

		printf("%-40s old %5.1f Mb/s %6.0f us lost %4.1f%%   "
		    "new %5.1f Mb/s %6.0f us lost %4.1f%%  %s\n", links[i].name,
		    rates[m0] / 2.0, a0, l0, rates[m1] / 2.0, a1, l1,
		    ok ? "ok" : "WRONG");
		bad |= !ok;
	}
	{
		static const struct link slow = { "burst that favours slow rates",
		    { .55, .5, .42, .33, .25, 0, 0, 0 },
		    { .7, .7, .7, .7, .7, .3, .1, 0 }, 0, 0 };
		int a = recovery(&links[1], &links[3]);
		int b = recovery(&links[1], &slow);

		/* some 100 long frames a second: 20 s, mostly 5 */
		printf("below 18 Mb/s after a burst, worst of 200: %d and %d "
		    "long frames  %s\n", a, b, a <= 2000 && b <= 2000 ?
		    "ok" : "WRONG");
		bad |= a > 2000 || b > 2000;
	}
	return bad;
}

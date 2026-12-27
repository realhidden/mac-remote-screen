/*	$NetBSD$	*/

/*
 * bwn_rate11g.h -- choosing among the legacy OFDM rates (6-54 Mb/s) by air
 * time. No kernel dependencies: tests/rate11g.c runs it on a host.
 *
 * The ladder in bwn_rate.c goes by tries per frame alone. That suits 5 GHz,
 * where a good rate needs hardly a retry. On a busy 2.4 GHz channel every
 * rate loses the same share to collisions (seen: 1.4 tries at 6 and at
 * 24 Mb/s, on a 50 dB link), so it sinks to 6 Mb/s and stays there, where a
 * frame takes four times as long. Or, with only short frames to send, it
 * climbs to rates that lose every long one.
 *
 * Here a rate costs its air time per try times its tries per frame. Another
 * rate is tried out with single long frames before the switch: the next
 * faster one, 24 Mb/s when below it (after a burst of interference the way
 * back one by one is long), and the next slower one when there are many
 * retries.
 */
#ifndef BWN_RATE11G_H
#define BWN_RATE11G_H

#define BWN_11G_N		8
#define BWN_11G_WINDOW		48	/* frames per decision */
#define BWN_11G_DOWN		24	/* 1.5 tries per frame, x16: look lower */
#define BWN_11G_BROKEN		64	/* 4 tries per frame, x16: leave at once */
#define BWN_11G_PROBES		8	/* long frames that decide on a rate */
#define BWN_11G_PROBE_LEN	500	/* bytes; short frames prove nothing */
#define BWN_11G_GAP_MIN		16	/* long frames between two probes */
#define BWN_11G_GAP_MAX		64

struct bwn_11g {
	unsigned char	n, idx;
	unsigned char	home;			/* where it began */
	unsigned char	probe;			/* being tried out; idx: none */
	unsigned char	rate[BWN_11G_N];	/* 500 kb/s units, ascending */
	unsigned int	cur;			/* tries at idx, x16; 0 unknown */
	unsigned int	wn, wsum;		/* this window */
	unsigned int	pn, psum;		/* the probes so far */
	unsigned int	gap, since;		/* long frames */
};

/* What a delivered 1000-byte frame costs at entry i with t/16 tries. */
static inline unsigned int
bwn_11g_cost(const struct bwn_11g *s, unsigned int i, unsigned int t)
{
	/* 8000 bits, and 150 us of backoff, preamble and acknowledgement */
	return (16000 / s->rate[i] + 150) * t;
}

/* Which rate to try out next. */
static inline void
bwn_11g_next(struct bwn_11g *s)
{
	unsigned int last = s->probe, i = s->idx;

	if (s->cur >= BWN_11G_DOWN && i > 0 && last != i - 1)
		s->probe = i - 1;
	else if (i + 1 < s->home && last != s->home)
		s->probe = s->home;
	else
		s->probe = i + 1 < s->n ? i + 1 : i;
	s->pn = s->psum = s->since = 0;
}

/* `cur`: what is known of the rate already, or 0. */
static inline void
bwn_11g_move(struct bwn_11g *s, unsigned int idx, unsigned int cur)
{
	s->idx = s->probe = (unsigned char)idx;
	s->cur = cur;
	s->wn = s->wsum = 0;
	s->gap = BWN_11G_GAP_MIN;
	bwn_11g_next(s);
}

/* rate[] and n are set; begin at the fastest entry up to `start`. */
static inline void
bwn_11g_reset(struct bwn_11g *s, unsigned int start)
{
	unsigned int i, idx = 0;

	for (i = 0; i < s->n; i++)
		if (s->rate[i] <= start)
			idx = i;
	s->home = (unsigned char)idx;
	bwn_11g_move(s, idx, 0);
}

/* The entry for the next frame: now and then a long one tries another. */
static inline unsigned int
bwn_11g_pick(struct bwn_11g *s, unsigned int len)
{

	if (len < BWN_11G_PROBE_LEN || s->cur == 0 || s->probe == s->idx ||
	    ++s->since < s->gap)
		return s->idx;
	s->since = 0;
	return s->probe;
}

/* A frame at `rate` is done, after 1-8 tries (8: never acknowledged). */
static inline void
bwn_11g_done(struct bwn_11g *s, unsigned int rate, unsigned int tries)
{
	unsigned int t;

	if (s->probe != s->idx && rate == s->rate[s->probe]) {
		s->psum += tries;
		s->pn++;
		if (tries < 8 && s->pn < BWN_11G_PROBES)
			return;
		t = s->psum * 16 / s->pn;
		/* a tenth better than what the present rate needs */
		if (tries < 8 && s->cur != 0 &&
		    bwn_11g_cost(s, s->probe, t) * 10 <
		    bwn_11g_cost(s, s->idx, s->cur) * 9)
			bwn_11g_move(s, s->probe, t);
		else {
			s->gap = s->gap * 2 > BWN_11G_GAP_MAX ?
			    BWN_11G_GAP_MAX : s->gap * 2;
			bwn_11g_next(s);
		}
		return;
	}
	if (rate != s->rate[s->idx])
		return;		/* queued before a change */

	s->wsum += tries;
	s->wn++;
	/* A rate that kills every frame is left after a few, not after 48. */
	if (s->wn < BWN_11G_WINDOW &&
	    (s->wn < 6 || s->wsum * 16 < BWN_11G_BROKEN * 2 * s->wn * 7 / 8))
		return;
	t = s->wsum * 16 / s->wn;
	s->wn = s->wsum = 0;
	if (t >= BWN_11G_BROKEN && s->idx > 0) {
		bwn_11g_move(s, s->idx - 1, 0);
		return;
	}
	s->cur = s->cur == 0 ? t : (s->cur + t) / 2;
	/* Many retries: see about the slower rate first. */
	if (s->cur >= BWN_11G_DOWN && s->idx > 0 && s->probe > s->idx &&
	    s->pn == 0) {
		s->gap = BWN_11G_GAP_MIN;
		bwn_11g_next(s);
	}
}

#endif

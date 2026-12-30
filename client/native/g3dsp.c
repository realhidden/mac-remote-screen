/*
 * What libavcodec does pixel by pixel in C without AltiVec, two at a time: a 32-bit register holds pixels k and k + 2,
 * 16 bits each. Same results; av.c puts them into the decoder's tables. Big-endian only, and it reads up to 4 bytes
 * past what it needs, which the pictures' edges allow.
 */
#include <stddef.h>
#include <string.h>
#include "ppc.h"

const uint8_t *mrs_g3_lines[13], **mrs_g3_line = mrs_g3_lines;

#define TWO	0x00ff00ffU
#define INLINE	static inline __attribute__((always_inline))

INLINE uint32_t rd(const uint8_t *p) { return *(const uint32_t *)p; }
INLINE void wr(uint8_t *p, uint32_t v) { *(uint32_t *)p = v; }

/* (a * (8 - f) + b * f): the lanes do not mix, the sum is what counts. */
INLINE uint32_t mix(uint32_t a, uint32_t b, int f) { return (a << 3) + (b - a) * f; }

/* (a + b + 1) / 2, four pixels at a time. */
INLINE uint32_t mean(uint32_t a, uint32_t b) { return (a | b) - ((a ^ b) >> 1 & 0x7f7f7f7f); }

INLINE void halves(uint8_t *d, const uint8_t *s, const uint8_t *o, ptrdiff_t n, int h)
{
	for (; h > 0; h--, d += n, s += n, o += n) {
		uint32_t a = rd(s), b = rd(o), c = rd(s + 4), e = rd(o + 4);

		wr(d, mean(a, b));
		wr(d + 4, mean(c, e));
	}
}

/* (a + b + c + d + 2) / 4 */
INLINE void quads(uint8_t *d, const uint8_t *s, ptrdiff_t n, int h)
{
	uint32_t a = 0, b = 0, c = 0, e = 0;

	for (int j = -1; j < h; j++, s += n) {
		uint32_t v = rd(s), v1 = rd(s + 1), w = rd(s + 4), w1 = rd(s + 5);
		uint32_t a1 = (v >> 8 & TWO) + (v1 >> 8 & TWO), b1 = (v & TWO) + (v1 & TWO);
		uint32_t c1 = (w >> 8 & TWO) + (w1 >> 8 & TWO), e1 = (w & TWO) + (w1 & TWO);

		if (j >= 0) {
			wr(d, (a + a1 + 0x20002 >> 2 & TWO) << 8 | (b + b1 + 0x20002 >> 2 & TWO));
			wr(d + 4, (c + c1 + 0x20002 >> 2 & TWO) << 8 | (e + e1 + 0x20002 >> 2 & TWO));
			d += n;
		}
		a = a1; b = b1; c = c1; e = e1;
	}
}

void mrs_g3_chroma8(uint8_t *d, const uint8_t *s, ptrdiff_t n, int h, int x, int y)
{
	mrs_g3_ahead();
	if ((x | y) == 0) {
		if (((uintptr_t)s & 7) == 0)
			for (; h > 0; h--, d += n, s += n)
				*(double *)d = *(const double *)s;
		for (; h > 0; h--, d += n, s += n) {
			uint32_t a = rd(s), b = rd(s + 4);

			wr(d, a);
			wr(d + 4, b);
		}
	} else if (((x | y) & 3) == 0) {	/* halves: what whole luma pixels leave */
		if (x == 0 || y == 0)
			halves(d, s, s + (x != 0 ? 1 : n), n, h);
		else
			quads(d, s, n, h);
	} else if (y == 0) {
		for (; h > 0; h--, d += n, s += n)
			for (int i = 0; i < 8; i += 4) {
				uint32_t v = rd(s + i), l0 = v >> 8 & TWO, l1 = v & TWO, l2 = rd(s + i + 2) >> 8 & TWO;

				wr(d + i, (mix(l0, l1, x) + 0x40004 >> 3 & TWO) << 8 | (mix(l1, l2, x) + 0x40004 >> 3 & TWO));
			}
	} else if (x == 0) {
		uint32_t v = rd(s), w = rd(s + 4), a = v >> 8 & TWO, b = v & TWO, c = w >> 8 & TWO, e = w & TWO;

		for (; h > 0; h--, d += n) {
			uint32_t a1, b1, c1, e1;

			s += n;
			v = rd(s);
			w = rd(s + 4);
			a1 = v >> 8 & TWO; b1 = v & TWO; c1 = w >> 8 & TWO; e1 = w & TWO;
			wr(d, (mix(a, a1, y) + 0x40004 >> 3 & TWO) << 8 | (mix(b, b1, y) + 0x40004 >> 3 & TWO));
			wr(d + 4, (mix(c, c1, y) + 0x40004 >> 3 & TWO) << 8 | (mix(e, e1, y) + 0x40004 >> 3 & TWO));
			a = a1; b = b1; c = c1; e = e1;
		}
	} else {
		uint32_t a = 0, b = 0, c = 0, e = 0;

		for (int j = -1; j < h; j++, s += n) {
			uint32_t v = rd(s), w = rd(s + 4), l1 = v & TWO, l5 = w & TWO;
			uint32_t a1 = mix(v >> 8 & TWO, l1, x), b1 = mix(l1, rd(s + 2) >> 8 & TWO, x);
			uint32_t c1 = mix(w >> 8 & TWO, l5, x), e1 = mix(l5, rd(s + 6) >> 8 & TWO, x);

			if (j >= 0) {
				wr(d, (mix(a, a1, y) + 0x200020 >> 6 & TWO) << 8 | (mix(b, b1, y) + 0x200020 >> 6 & TWO));
				wr(d + 4, (mix(c, c1, y) + 0x200020 >> 6 & TWO) << 8 | (mix(e, e1, y) + 0x200020 >> 6 & TWO));
				d += n;
			}
			a = a1; b = b1; c = c1; e = e1;
		}
	}
}

/* Both halves of t - bias to 0..255. Rare; no call, which would cost every caller a stack frame. */
INLINE uint32_t clip2(uint32_t t, uint32_t bias)
{
	uint32_t x = t + 0x80008000 - bias, up = x >> 15 & 0x00010001, over = (x >> 8 | x >> 9) & 0x00010001;

	return (x | ((over << 8) - over)) & ((up << 8) - up);
}

/* The six taps 1 -5 20 20 -5 1, rounded: a the outer two together, b, c the inner. 2560 more keeps it above 0. */
INLINE uint32_t taps(uint32_t a, uint32_t b, uint32_t c)
{
	uint32_t t = (c << 2) + 0x02000200 - b, r;

	t = (t << 2) + t + a + 0x00100010 >> 5 & 0x07ff07ff;
	r = t - 0x00500050;
	return __builtin_expect(r & 0xff00ff00, 0) ? clip2(t, 0x00500050) : r;
}

INLINE uint32_t avg(uint32_t a, uint32_t b) { return (a | b) - ((a ^ b) >> 1 & 0x7f7f7f7f); }

/* Between two columns; averaged with `o` if given. */
INLINE void across(uint8_t *d, const uint8_t *s, const uint8_t *o, ptrdiff_t n, ptrdiff_t on, int size)
{
	for (int j = 0; j < size; j++, d += n, s += n, o += on) {
		if ((j & 3) == 0)
			mrs_g3_ahead();
		uint32_t v = rd(s - 2), w = rd(s);
		uint32_t m2 = v >> 8 & TWO, m1 = v & TWO, l0 = w >> 8 & TWO, l1 = w & TWO;

		for (int i = 0; i < size; i += 4) {
			uint32_t l2, l3, l4, l5, r;

			v = rd(s + i + 2);
			w = rd(s + i + 4);
			l2 = v >> 8 & TWO; l3 = v & TWO; l4 = w >> 8 & TWO; l5 = w & TWO;
			r = taps(m2 + l3, m1 + l2, l0 + l1) << 8 | taps(m1 + l4, l0 + l3, l1 + l2);
			wr(d + i, on ? avg(r, rd(o + i)) : r);
			m2 = l2; m1 = l3; l0 = l4; l1 = l5;
		}
	}
}

/* Between two rows. */
INLINE void down(uint8_t *d, const uint8_t *s, const uint8_t *o, ptrdiff_t n, ptrdiff_t on, int size)
{
	for (int i = 0; i < size; i += 4) {
		const uint8_t *p = s + i - 2 * n;
		uint32_t v, e[5], f[5];

		mrs_g3_ahead();

		for (int k = 0; k < 5; k++, p += n) {
			v = rd(p);
			e[k] = v >> 8 & TWO;
			f[k] = v & TWO;
		}
#pragma clang loop unroll(full)
		for (int j = 0; j < size; j++, p += n) {
			uint32_t e5, f5, r;

			v = rd(p);
			e5 = v >> 8 & TWO;
			f5 = v & TWO;
			r = taps(e[0] + e5, e[1] + e[4], e[2] + e[3]) << 8 | taps(f[0] + f5, f[1] + f[4], f[2] + f[3]);
			wr(d + i + j * n, on ? avg(r, rd(o + i + j * on)) : r);
			e[0] = e[1]; e[1] = e[2]; e[2] = e[3]; e[3] = e[4]; e[4] = e5;
			f[0] = f[1]; f[1] = f[2]; f[2] = f[3]; f[3] = f[4]; f[4] = f5;
		}
	}
}

/* Whole pixels, w a multiple of 8 and at most 64. d is 8-byte aligned. */
INLINE void whole(uint8_t *d, const uint8_t *s, ptrdiff_t n, int w, int h, int doubles)
{
	for (; h > 0; h--, d += n, s += n) {
		if ((h & 3) == 0)
			mrs_g3_ahead();
		for (int i = 0; i < w; i += 8)
			if (doubles)
				*(double *)(d + i) = *(const double *)(s + i);
			else {
				uint32_t a = rd(s + i), b = rd(s + i + 4);

				wr(d + i, a);
				wr(d + i + 4, b);
			}
	}
}

/* A cache line: made, not read. `next` is read after it. */
INLINE void line(uint8_t *d, const uint8_t *s, const uint8_t *next, int doubles)
{
	__asm volatile("dcbt 0,%0; dcbz 0,%1" :: "r"(next), "r"(d) : "memory");
	if (doubles) {
		const double *f = (const double *)s;
		double *t = (double *)d, a = f[0], b = f[1], c = f[2], e = f[3];

		t[0] = a; t[1] = b; t[2] = c; t[3] = e;
	} else
		for (int i = 0; i < 32; i += 8) {
			uint32_t a = rd(s + i), b = rd(s + i + 4);

			wr(d + i, a);
			wr(d + i + 4, b);
		}
}

INLINE void wide(uint8_t *d, const uint8_t *s, ptrdiff_t n, int two, int h, int doubles)
{
	for (; h > 0; h--, d += n, s += n) {
		mrs_g3_ahead();
		if (two) {
			line(d, s, s + 32, doubles);
			line(d + 32, s + 32, s + n, doubles);
		} else
			line(d, s, s + n, doubles);
	}
}

/* For macroblocks that moved together (ffmpeg-h264.patch). */
void mrs_g3_block(uint8_t *d, const uint8_t *s, ptrdiff_t n, int w, int h)
{
	int doubles = ((uintptr_t)s & 7) == 0;

	if (((uintptr_t)d & 31) == 0 && (n & 31) == 0 && w == 64)
		doubles ? wide(d, s, n, 1, h, 1) : wide(d, s, n, 1, h, 0);
	else if (((uintptr_t)d & 31) == 0 && (n & 31) == 0 && w == 32)
		doubles ? wide(d, s, n, 0, h, 1) : wide(d, s, n, 0, h, 0);
	else
		doubles ? whole(d, s, n, w, h, 1) : whole(d, s, n, w, h, 0);
}

static void q16_0(uint8_t *d, const uint8_t *s, ptrdiff_t n) { ((uintptr_t)s & 7) == 0 ? whole(d, s, n, 16, 16, 1) : whole(d, s, n, 16, 16, 0); }
static void q8_0(uint8_t *d, const uint8_t *s, ptrdiff_t n) { ((uintptr_t)s & 7) == 0 ? whole(d, s, n, 8, 8, 1) : whole(d, s, n, 8, 8, 0); }

/* The table of quarter-pixel positions, x + 4 y. 10 stays libavcodec's, and 6, 9, 11 and 14 start from its 10. */
static mrs_qpel middle16, middle8;
#define SIZE(z) \
static void q##z##_1(uint8_t *d, const uint8_t *s, ptrdiff_t n) { across(d, s, s, n, n, z); } \
static void q##z##_2(uint8_t *d, const uint8_t *s, ptrdiff_t n) { across(d, s, s, n, 0, z); } \
static void q##z##_3(uint8_t *d, const uint8_t *s, ptrdiff_t n) { across(d, s, s + 1, n, n, z); } \
static void q##z##_4(uint8_t *d, const uint8_t *s, ptrdiff_t n) { down(d, s, s, n, n, z); } \
static void q##z##_8(uint8_t *d, const uint8_t *s, ptrdiff_t n) { down(d, s, s, n, 0, z); } \
static void q##z##_12(uint8_t *d, const uint8_t *s, ptrdiff_t n) { down(d, s, s + n, n, n, z); } \
static __attribute__((noinline)) void q##z##_with_h(uint8_t *d, const uint8_t *s, ptrdiff_t n) { across(d, s, d, n, n, z); } \
static __attribute__((noinline)) void q##z##_with_v(uint8_t *d, const uint8_t *s, ptrdiff_t n) { down(d, s, d, n, n, z); } \
static void q##z##_5(uint8_t *d, const uint8_t *s, ptrdiff_t n) { q##z##_2(d, s, n); q##z##_with_v(d, s, n); } \
static void q##z##_7(uint8_t *d, const uint8_t *s, ptrdiff_t n) { q##z##_2(d, s, n); q##z##_with_v(d, s + 1, n); } \
static void q##z##_13(uint8_t *d, const uint8_t *s, ptrdiff_t n) { q##z##_2(d, s + n, n); q##z##_with_v(d, s, n); } \
static void q##z##_15(uint8_t *d, const uint8_t *s, ptrdiff_t n) { q##z##_2(d, s + n, n); q##z##_with_v(d, s + 1, n); } \
static void q##z##_6(uint8_t *d, const uint8_t *s, ptrdiff_t n) { middle##z(d, s, n); q##z##_with_h(d, s, n); } \
static void q##z##_14(uint8_t *d, const uint8_t *s, ptrdiff_t n) { middle##z(d, s, n); q##z##_with_h(d, s + n, n); } \
static void q##z##_9(uint8_t *d, const uint8_t *s, ptrdiff_t n) { middle##z(d, s, n); q##z##_with_v(d, s, n); } \
static void q##z##_11(uint8_t *d, const uint8_t *s, ptrdiff_t n) { middle##z(d, s, n); q##z##_with_v(d, s + 1, n); }
SIZE(16)
SIZE(8)

void mrs_g3_qpel(mrs_qpel *t16, mrs_qpel *t8)
{
	static const mrs_qpel a[16] = { q16_0, q16_1, q16_2, q16_3, q16_4, q16_5, q16_6, q16_7, q16_8, q16_9, NULL, q16_11, q16_12, q16_13, q16_14, q16_15 };
	static const mrs_qpel b[16] = { q8_0, q8_1, q8_2, q8_3, q8_4, q8_5, q8_6, q8_7, q8_8, q8_9, NULL, q8_11, q8_12, q8_13, q8_14, q8_15 };

	middle16 = t16[10];
	middle8 = t8[10];
	for (int i = 0; i < 16; i++) {
		if (a[i] != NULL)
			t16[i] = a[i];
		if (b[i] != NULL)
			t8[i] = b[i];
	}
}

/*
 * The inverse transform, two columns at a time. A register is hi * 65536 + lo with signed halves, so sums need no care;
 * to take the halves apart B is added first, which makes both positive.
 */
#define B	0x80008000U
#define HALF(u)	((u) >> 1 & 0x7fff7fff)	/* of a + B: a / 2 + B / 2 */

/* In: a + B each. Out: + B, and `r` more. */
#define PASS(a, b, c, d, r) do { \
	uint32_t z0 = a + c, z1 = a - c, z2 = HALF(b) - d, z3 = b + HALF(d); \
 \
	a = z0 + z3 + (r) - 0x40014000; /* 3.5 B - 2.5 B, and so on */ \
	b = z1 + z2 + (r) + 0xc000c000; \
	c = z1 - z2 + (r) + 0x40004000; \
	d = z0 - z3 + (r) + 0x40004000; \
} while (0)

/* A row of four pixels: e, o are what to add to pixels 0, 2 and 1, 3. */
INLINE void add4(uint8_t *d, uint32_t e, uint32_t o, uint32_t two)
{
	uint32_t v = rd(d);

	e += v >> 8 & two;
	o += v & two;
	if (__builtin_expect((e | o) & ~two, 0)) {
		e = clip2(e, 0);
		o = clip2(o, 0);
	}
	wr(d, e << 8 | o);
}

INLINE void clear(int16_t *b)
{
	uint32_t *w = (uint32_t *)b;

	w[0] = w[1] = w[2] = w[3] = w[4] = w[5] = w[6] = w[7] = 0;
}

void mrs_g3_idct(uint8_t *d, int16_t *b, ptrdiff_t n)
{
	const uint32_t *w = (const uint32_t *)b;
	uint32_t a0 = w[0] ^ B, a1 = w[2] ^ B, a2 = w[4] ^ B, a3 = w[6] ^ B;
	uint32_t b0 = w[1] ^ B, b1 = w[3] ^ B, b2 = w[5] ^ B, b3 = w[7] ^ B;
	uint32_t p0, p1, p2, p3, q0, q1, q2, q3, two;

	clear(b);
	PASS(a0, a1, a2, a3, 0);
	PASS(b0, b1, b2, b3, 0);
#define HI(x, y) ((x & 0xffff0000) | y >> 16)
#define LO(x, y) (x << 16 | (y & 0xffff))
	p0 = HI(a0, a2); p1 = LO(a0, a2); p2 = HI(b0, b2); p3 = LO(b0, b2);
	q0 = HI(a1, a3); q1 = LO(a1, a3); q2 = HI(b1, b3); q3 = LO(b1, b3);
	PASS(p0, p1, p2, p3, 0x00200020);
	PASS(q0, q1, q2, q3, 0x00200020);
	two = TWO;
	__asm("" : "+r"(two));
#define SIX(x) ((x >> 6 & 0x03ff03ff) - 0x02000200)
	add4(d, SIX(p0), SIX(q0), two);
	add4(d += n, SIX(p1), SIX(q1), two);
	add4(d += n, SIX(p2), SIX(q2), two);
	add4(d + n, SIX(p3), SIX(q3), two);
	mrs_g3_ahead();	/* last: a jump, no stack frame */
}

void mrs_g3_idct_dc(uint8_t *d, int16_t *b, ptrdiff_t n)
{
	uint32_t v = (b[0] + 32) >> 6, two = TWO;

	__asm("" : "+r"(two)); /* and its complement, not two constants */
	b[0] = 0;
	v += v << 16;
	add4(d, v, v, two);
	add4(d += n, v, v, two);
	add4(d += n, v, v, two);
	add4(d + n, v, v, two);
	mrs_g3_ahead();
}

/* Where a block's count of coefficients is: scan8 in h264_parse.h. */
static const uint8_t luma8[16] = { 12, 13, 20, 21, 14, 15, 22, 23, 28, 29, 36, 37, 30, 31, 38, 39 };
static const uint8_t chroma8[4] = { 0, 1, 8, 9 };

void mrs_g3_idct16(uint8_t *d, const int *at, int16_t *b, int n, const uint8_t *count)
{
	for (int i = 0; i < 16; i++, b += 16) {
		int c = count[luma8[i]];

		if (c == 0)
			continue;
		if (c == 1 && b[0] != 0)
			mrs_g3_idct_dc(d + at[i], b, n);
		else
			mrs_g3_idct(d + at[i], b, n);
	}
}

void mrs_g3_idct16intra(uint8_t *d, const int *at, int16_t *b, int n, const uint8_t *count)
{
	for (int i = 0; i < 16; i++, b += 16)
		if (count[luma8[i]] != 0)
			mrs_g3_idct(d + at[i], b, n);
		else if (b[0] != 0)
			mrs_g3_idct_dc(d + at[i], b, n);
}

void mrs_g3_idct8(uint8_t **d, const int *at, int16_t *b, int n, const uint8_t *count)
{
	for (int j = 1; j < 3; j++)
		for (int i = 0; i < 4; i++) {
			int k = j * 16 + i;

			if (count[12 + 40 * j + chroma8[i]] != 0)
				mrs_g3_idct(d[j - 1] + at[k], b + k * 16, n);
			else if (b[k * 16] != 0)
				mrs_g3_idct_dc(d[j - 1] + at[k], b + k * 16, n);
		}
}

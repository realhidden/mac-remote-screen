/* PowerPC without AltiVec, 32-bit framebuffer in the CPU's byte order: pictures go there without the detour over RAM. */
#include <string.h>
#include "ppc.h"

/*
 * Video memory mapped cacheable (rage.c): a line that leaves the cache crosses PCI as one burst of 32 bytes, against
 * four transactions for four doubles. So whole lines only: claimed, as reading them would cost more, and pushed out.
 */
int mrs_g3_burst;
uint8_t *mrs_g3_fb, *mrs_g3_fb_end;	/* the framebuffer mapped that way */

static void lines(uint8_t *dst, const uint8_t *src, int n)
{
	for (; n > 0; n--, dst += 32, src += 32) {
		const double *s = (const double *)src;
		volatile double *d = (volatile double *)dst;
		double a = s[0], b = s[1], c = s[2], e = s[3];

		__asm volatile("dcbz 0,%0" :: "r"(dst) : "memory");
		d[0] = a; d[1] = b; d[2] = c; d[3] = e;
		__asm volatile("dcbf 0,%0" :: "r"(dst) : "memory");
	}
}

/* Two pixels a store: PCI takes them in one go. n is a multiple of 8, both are 8-byte aligned. */
void mrs_g3_copy(uint8_t *dst, const uint8_t *src, int n)
{
	volatile double *d = (volatile double *)dst;
	const double *s = (const double *)src;

	if (dst >= mrs_g3_fb && dst < mrs_g3_fb_end) {
		lines(dst, src, n / 32);
		return;
	}
	for (n /= 8; n >= 4; n -= 4, d += 4, s += 4) {
		double a = s[0], b = s[1], c = s[2], e = s[3];

		d[0] = a; d[1] = b; d[2] = c; d[3] = e;
	}
	while (n-- > 0)
		*d++ = *s++;
}

#define LOW 384
static uint8_t clip[LOW + 1024];
static int luma[256], ub[256], ug[256], vg[256], vr[256];

/* Macroblocks x0..x1 of the rows y0..y1 as X R G B words; dst is where row y0 begins. The arithmetic of decoder/yuv.rs. */
void mrs_g3_rgb(const struct mrs_pic *p, uint8_t *dst, int pitch, int x0, int x1, int yy)
{
	int y0 = yy >> 16, y1 = yy & 0xffff, end = x1 * 16 < p->w ? x1 * 16 : p->w;
	union { uint32_t w[16]; double d[8]; } o;

	if (vr[255] == 0) {
		for (int i = 0; i < (int)sizeof(clip); i++)
			clip[i] = i < LOW ? 0 : i > LOW + 255 ? 255 : i - LOW;
		for (int i = 0; i < 256; i++) {
			luma[i] = 298 * (i - 16) + 128 + LOW * 256;
			ub[i] = 516 * (i - 128);
			ug[i] = -100 * (i - 128);
			vg[i] = -208 * (i - 128);
			vr[i] = 409 * (i - 128);
		}
	}
	for (int y = y0; y < y1; y++, dst += pitch) {
		const uint8_t *Y = p->y + y * p->sy, *U = p->cb + y / 2 * p->sc, *V = p->cr + y / 2 * p->sc;

		for (int x = x0 * 16; x < end; x += 16) {
			for (int i = 0; i < 16; i += 2) {
				int u = U[(x + i) >> 1], v = V[(x + i) >> 1];
				int b = ub[u], g = ug[u] + vg[v], r = vr[v], l = luma[Y[x + i]];

				o.w[i] = clip[(l + r) >> 8] << 16 | clip[(l + g) >> 8] << 8 | clip[(l + b) >> 8];
				l = luma[Y[x + i + 1]];
				o.w[i + 1] = clip[(l + r) >> 8] << 16 | clip[(l + g) >> 8] << 8 | clip[(l + b) >> 8];
			}
			mrs_g3_copy(dst + x * 4, (uint8_t *)o.w, end - x >= 16 ? 64 : (end - x) * 4 & ~7);
		}
	}
}

/* One macroblock into a buffer of planes for w * h pixels (whole macroblocks). The overlay stops at 768 columns. */
void mrs_g3_mb(uint8_t *dst, int w, int h, int mx, int my, const uint8_t *y, const uint8_t *cb, const uint8_t *cr, int sy, int sc)
{
	volatile double *d;
	uint8_t *c;

	if (mx >= MRS_RAGE_MBS)
		return;
	w = MRS_RAGE_PITCH(w);
	d = (volatile double *)(dst + my * 16 * w + mx * 16);
	c = dst + w * h + my * 4 * w + mx * 8;
	for (int i = 0; i < 16; i++, d += w / 8, y += sy) {
		double a = ((const double *)y)[0], b = ((const double *)y)[1];

		d[0] = a;
		d[1] = b;
	}
	d = (volatile double *)c;
	for (int i = 0; i < 8; i++, d += w / 16, cb += sc)
		*d = *(const double *)cb;
	d = (volatile double *)(c + w * h / 4);
	for (int i = 0; i < 8; i++, d += w / 16, cr += sc)
		*d = *(const double *)cr;
}

/*
 * The same in whole lines, for `mrs_g3_burst`: of the four macroblocks from mx on (a multiple of 4) at least those in
 * `mask`. y, cb and cr are where the first one is.
 */
void mrs_g3_four(uint8_t *dst, int w, int h, int mx, int my, int mask, const uint8_t *y, const uint8_t *cb, const uint8_t *cr, int sy, int sc)
{
	uint8_t *d, *c;

	if (mx >= MRS_RAGE_MBS)
		return;
	w = MRS_RAGE_PITCH(w);
	d = dst + my * 16 * w + mx * 16;
	c = dst + w * h + my * 4 * w + mx * 8;
	if (mask & 3 && mask & 12)
		for (int i = 0; i < 16; i++, d += w, y += sy)
			lines(d, y, 2);
	else
		for (int i = 0, o = mask & 3 ? 0 : 32; i < 16; i++, d += w, y += sy)
			lines(d + o, y + o, 1);
	for (int i = 0; i < 8; i++)
		lines(c + i * w / 2, cb + i * sc, 1);
	for (int i = 0; i < 8; i++)
		lines(c + w * h / 4 + i * w / 2, cr + i * sc, 1);
}

/* Macroblocks x0..x1 of row my, after the picture. */
void mrs_g3_planes(const struct mrs_pic *p, uint8_t *dst, int my, int x0, int x1)
{
	int w = (p->w + 15) & ~15, h = (p->h + 15) & ~15;

	if (mrs_g3_burst) {
		for (int x = x0 & ~3; x < x1; x += 4) {
			int from = x0 > x ? x0 - x : 0, to = x1 - x < 4 ? x1 - x : 4;

			mrs_g3_four(dst, w, h, x, my, (1 << to) - (1 << from), p->y + my * 16 * p->sy + x * 16,
			    p->cb + my * 8 * p->sc + x * 8, p->cr + my * 8 * p->sc + x * 8, p->sy, p->sc);
		}
		return;
	}
	for (int x = x0; x < x1; x++)
		mrs_g3_mb(dst, w, h, x, my, p->y + my * 16 * p->sy + x * 16, p->cb + my * 8 * p->sc + x * 8,
		    p->cr + my * 8 * p->sc + x * 8, p->sy, p->sc);
}

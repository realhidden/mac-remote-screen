/* AltiVec: the only stores that reach video memory at speed (iMac G4: 127 MB/s; words 51, bytes 13). */
#include <altivec.h>
#include "ppc.h"
typedef vector unsigned char v16;

/* Macroblocks x0..x1 of rows y0..y1 as UYVY. Planes and dst are 16-byte aligned. */
void mrs_vmx_uyvy(const struct mrs_pic *p, uint8_t *dst, int pitch, int x0, int x1, int yy)
{
	int y0 = yy >> 16, y1 = yy & 0xffff;

	for (int y = y0; y < y1; y++) {
		const uint8_t *Y = p->y + y * p->sy, *U = p->cb + y / 2 * p->sc, *V = p->cr + y / 2 * p->sc;
		uint8_t *o = dst + y * pitch;

		for (int x = x0; x < x1; x++) {
			v16 u = vec_ld(x * 8, U), v = vec_ld(x * 8, V), l = vec_ld(x * 16, Y);
			v16 c = x & 1 ? vec_mergel(u, v) : vec_mergeh(u, v);

			vec_st(vec_mergeh(c, l), x * 32, o);
			vec_st(vec_mergel(c, l), x * 32 + 16, o);
		}
	}
}

/* One macroblock as UYVY. */
void mrs_vmx_mb(uint8_t *o, int pitch, const uint8_t *Y, const uint8_t *U, const uint8_t *V, int sy, int sc)
{
	v16 pu = vec_lvsl(0, U), pv = vec_lvsl(0, V); /* 8-byte aligned: one load each */

	for (int y = 0; y < 16; y++, Y += sy, o += pitch) {
		v16 u = vec_ld(0, U), v = vec_ld(0, V), l = vec_ld(0, Y);
		v16 c = vec_mergeh(vec_perm(u, u, pu), vec_perm(v, v, pv));

		vec_st(vec_mergeh(c, l), 0, o);
		vec_st(vec_mergel(c, l), 16, o);
		if (y & 1) {
			U += sc;
			V += sc;
		}
	}
}

/* n is a multiple of 16 and dst aligned; src need not be. */
void mrs_vmx_copy(uint8_t *dst, const uint8_t *src, int n)
{
	v16 perm = vec_lvsl(0, src), a = vec_ld(0, src);

	for (int i = 0; i < n; i += 16) {
		v16 b = vec_ld(i + 15, src);

		vec_st(vec_perm(a, b, perm), i, dst);
		/* aligned: b was this block itself, not the next */
		a = ((uintptr_t)src & 15) ? b : i + 16 < n ? vec_ld(i + 16, src) : b;
	}
}

/* n is a multiple of 16, both aligned. */
int mrs_vmx_equal(const uint8_t *a, const uint8_t *b, int n)
{
	int i = 0;

	for (; i + 64 <= n; i += 64) {
		v16 d = vec_or(vec_or(vec_xor(vec_ld(i, a), vec_ld(i, b)), vec_xor(vec_ld(i + 16, a), vec_ld(i + 16, b))),
		    vec_or(vec_xor(vec_ld(i + 32, a), vec_ld(i + 32, b)), vec_xor(vec_ld(i + 48, a), vec_ld(i + 48, b))));

		if (vec_any_ne(d, vec_splat_u8(0)))
			return 0;
	}
	for (; i < n; i += 16)
		if (vec_any_ne(vec_ld(i, a), vec_ld(i, b)))
			return 0;
	return 1;
}

/* g3dsp.c against libavcodec's own C, on random pictures, positions and coefficients. For big-endian CPUs. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "libavcodec/h264chroma.h"
#include "libavcodec/h264dsp.h"
#include "libavcodec/h264idct.h"
#include "libavcodec/h264qpel.h"
#include "../ppc.h"

#define N 64
static _Alignas(16) uint8_t src[N * N], a[N * N], b[N * N];
static _Alignas(32) int16_t ca[768], cb[768];

static void fill(int kind)
{
	int v = rand();

	for (int i = 0; i < N * N; i++)
		src[i] = kind == 0 ? rand() : kind == 1 ? (rand() & 1) * 255 : v + (rand() & 7);
	for (int i = 0; i < N * N; i++)
		a[i] = b[i] = kind == 1 ? (rand() & 1) * 255 : rand();
}

static void coefs(int blocks, uint8_t *count)
{
	memset(ca, 0, sizeof(ca));
	for (int i = 0; i < blocks; i++) {
		int n = rand() % 4 ? rand() % 4 : rand() % 17, big = rand() & 1 ? 200 : n < 3 ? 8000 : 1500;

		for (int k = 0; k < n; k++)
			ca[i * 16 + (rand() % 3 ? rand() % 6 : rand() % 16)] = rand() % (2 * big) - big;
	}
	memcpy(cb, ca, sizeof(ca));
	for (int i = 0; i < 120; i++)
		count[i] = rand() % 3;
}

int main(void)
{
	H264ChromaContext c;
	H264QpelContext q;
	H264DSPContext d;
	mrs_qpel t16[16], t8[16];
	int bad = 0, n = 0;

	ff_h264chroma_init(&c, 8);
	ff_h264qpel_init(&q, 8);
	ff_h264dsp_init(&d, 8, 1);
	memcpy(t16, q.put_h264_qpel_pixels_tab[0], sizeof(t16));
	memcpy(t8, q.put_h264_qpel_pixels_tab[1], sizeof(t8));
	mrs_g3_qpel(t16, t8);
	for (int r = 0; r < 3000; r++) {
		const uint8_t *s = src + 8 * N + 8 + rand() % 16;
		int at[48], h = 2 << rand() % 3, i = r & 63;
		uint8_t count[120], *da[2] = { a + 8 * N, a + 40 * N }, *db[2] = { b + 8 * N, b + 40 * N };

#define SAME(what) do { n++; if (memcmp(a, b, sizeof(a)) || memcmp(ca, cb, sizeof(ca))) { if (bad++ < 9) printf("%s differs, %d\n", what, i); \
	memcpy(b, a, sizeof(a)); memcpy(cb, ca, sizeof(ca)); } } while (0)
		fill(r % 3);
		c.put_h264_chroma_pixels_tab[0](a + 8, s, N, h, i & 7, i >> 3);
		mrs_g3_chroma8(b + 8, s, N, h, i & 7, i >> 3);
		SAME("chroma");
		q.put_h264_qpel_pixels_tab[0][i & 15](a + 16, s, N);
		t16[i & 15](b + 16, s, N);
		SAME("16 * 16");
		q.put_h264_qpel_pixels_tab[1][i & 15](a + 8, s, N);
		t8[i & 15](b + 8, s, N);
		SAME("8 * 8");
		for (int k = 0; k < 48; k++)
			at[k] = k < 16 ? (k & 1) * 4 + (k >> 2 & 1) * 8 + ((k >> 1 & 1) * 4 + (k >> 3) * 8) * N : (k & 1) * 4 + (k >> 1 & 1) * 4 * N;
		coefs(48, count);
		ff_h264_idct_add_8_c(a + 4, ca, N);
		mrs_g3_idct(b + 4, cb, N);
		SAME("transform");
		ff_h264_idct_dc_add_8_c(a + 4, ca + 16, N);
		mrs_g3_idct_dc(b + 4, cb + 16, N);
		SAME("dc");
		d.h264_idct_add16(a + 16, at, ca, N, count);
		mrs_g3_idct16(b + 16, at, cb, N, count);
		SAME("16 blocks");
		coefs(48, count);
		d.h264_idct_add16intra(a + 16, at, ca, N, count);
		mrs_g3_idct16intra(b + 16, at, cb, N, count);
		SAME("16 intra blocks");
		coefs(48, count);
		d.h264_idct_add8(da, at, ca, N, count);
		mrs_g3_idct8(db, at, cb, N, count);
		SAME("chroma blocks");
	}
	printf("%d compared, %d differ\n", n, bad);
	return bad != 0;
}

/*
 * av.c with its shortcuts (macroblocks left alone, written to video memory on the way) against itself
 * without them, on recordings (MRSR, as capstream writes them). Fails when a picture or the video
 * memory differs. `-t`: only the CPU time. Also what image/netbsd/ffmpeg-profile.sh trains with.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include "../ppc.h"

#define MBS 8160

#ifndef __powerpc__
extern int ff_mrs_claim;
int mrs_has_altivec(void) { return ff_mrs_claim = 1; }
void mrs_vmx_mb(uint8_t *o, int pitch, const uint8_t *y, const uint8_t *u, const uint8_t *v, int sy, int sc)
{
	for (int j = 0; j < 16; j++)
		for (int i = 0; i < 16; i++) {
			o[j * pitch + i * 2] = (i & 1 ? v : u)[j / 2 * sc + i / 2];
			o[j * pitch + i * 2 + 1] = y[j * sy + i];
		}
}
void mrs_vmx_uyvy(const struct mrs_pic *p, uint8_t *o, int pitch, int x0, int x1, int yy)
{
	for (int j = yy >> 16; j < (yy & 0xffff); j++)
		for (int i = x0 * 16; i < x1 * 16; i++) {
			o[j * pitch + i * 2] = (i & 1 ? p->cr : p->cb)[j / 2 * p->sc + i / 2];
			o[j * pitch + i * 2 + 1] = p->y[j * p->sy + i];
		}
}
#endif

#ifdef MRS_G3 /* planes for the Rage Pro */
#define mrs_vmx_uyvy planes
static void planes(const struct mrs_pic *p, uint8_t *o, int pitch, int x0, int x1, int yy)
{
	for (int j = yy >> 16; j * 16 < (yy & 0xffff); j++)
		mrs_g3_planes(p, o, j, x0, x1);
}
#endif

static double cpu(void)
{
	struct rusage u;

	getrusage(RUSAGE_SELF, &u);
	return (u.ru_utime.tv_sec + u.ru_stime.tv_sec) * 1e3 + (u.ru_utime.tv_usec + u.ru_stime.tv_usec) / 1e3;
}

static int differ(const uint8_t *a, int sa, const uint8_t *b, int sb, int w, int h)
{
	int r = 0;

	for (int y = 0; y < h; y++)
		r |= memcmp(a + y * sa, b + y * sb, w);
	return r != 0;
}

static uint32_t sum(uint32_t r, const uint8_t *a, int s, int w, int h)
{
	for (int y = 0; y < h; y++)
		for (int x = 0; x < w; x++)
			r = (r ^ a[y * s + x]) * 0x01000193;
	return r;
}

static int run(const char *name, int timing)
{
	static uint8_t mb[MBS], mb2[MBS], wr[MBS];
	static uint32_t at[MBS];
	const struct mrs_beam none = { 0 };
	struct mrs_pic p, q, hold[2] = { { 0 } };
	uint32_t holds[3] = { 0 }, seq = 0, crc = 0x811c9dc5;
	uint8_t h[16], *buf = malloc(8 << 20), *mem[3], *ref;
	int slot[2] = { 0, 1 }, spare = 2, n = 0, whole = 0, bad = 0;
	void *d = mrs_av_open(), *e = mrs_av_open();
	FILE *f = fopen(name, "rb");
	double t0 = cpu();

	if (f == NULL || d == NULL || e == NULL || posix_memalign((void **)&ref, 32, MBS * 512))
		return perror(name), 1;
	for (int i = 0; i < 3; i++)
		if (posix_memalign((void **)&mem[i], 32, MBS * 512))
			return 1;
	memset(ref, 0, MBS * 512);
	for (int i = 0; i < 3; i++)
		memset(mem[i], 0, MBS * 512);
	while (fread(h, 1, 16, f) == 16) {
		int len = h[4] << 24 | h[5] << 16 | h[6] << 8 | h[7], first = n == 0, r, w, t;
		struct mrs_beam b = { n ? mem[spare] : NULL, at, seq + 1, wr, holds[spare], n };

		if (len > (8 << 20) - MRS_ROOM || fread(buf, 1, len, f) != (size_t)len)
			break;
		memset(wr, 0, n);
		memset(buf + len, 0x55, 64); /* read in place; e copies it */
		r = mrs_av_decode(d, buf, len, (8 << 20) - len, &p, mb, MBS, &b);
		if (!timing && mrs_av_decode(e, buf, len, 0, &q, mb2, MBS, &none) != r)
			bad++;
		if (r <= 0) {
			holds[spare] = 0;
			continue;
		}
		w = (p.w + 15) / 16;
		n = w * ((p.h + 15) / 16);
		seq++;
		t = r == 2 && !first;
		for (int i = 0; i < n; i++) {
			if (mb[i] || first)
				at[i] = seq;
			t &= at[i] <= holds[spare] || wr[i];
		}
		whole += t;
		if (!t)
			mrs_vmx_uyvy(&p, mem[spare], w * 32, 0, w, n / w * 16); /* whole macroblocks, as av.c */
		if (!timing) {
			crc = sum(sum(sum(crc, p.y, p.sy, p.w, p.h), p.cb, p.sc, p.w / 2, p.h / 2), p.cr, p.sc, p.w / 2, p.h / 2);
			mrs_vmx_uyvy(&q, ref, w * 32, 0, w, n / w * 16);
			bad += differ(p.y, p.sy, q.y, q.sy, p.w, p.h) || differ(p.cb, p.sc, q.cb, q.sc, p.w / 2, p.h / 2) ||
			    differ(p.cr, p.sc, q.cr, q.sc, p.w / 2, p.h / 2) || memcmp(ref, mem[spare], n * 512);
			mrs_av_unref(q.ref);
		}
		/* As the display does: a buffer goes on the panel, and pictures are held for a while. */
		holds[spare] = seq;
		t = slot[seq & 1];
		slot[seq & 1] = spare;
		spare = t;
		t = seq % 7 < 4;
		if (hold[t].ref)
			mrs_av_unref(hold[t].ref);
		hold[t] = p;
	}
	name = strrchr(name, '/') ? strrchr(name, '/') + 1 : name;
	if (timing)
		printf("%-24s %4u pictures: %.1f ms each\n", name, seq, (cpu() - t0) / seq);
	else
		printf("%-24s %4u pictures: %d written on the way, %d wrong, sum %08x\n", name, seq, whole, bad, crc);
	return bad != 0 || seq < 2;
}

int main(int argc, char **argv)
{
	int timing = argc > 1 && strcmp(argv[1], "-t") == 0, r = 0;

#ifdef MRS_G3
	mrs_g3_burst = getenv("BURST") != NULL;
#endif
	if (!mrs_has_altivec())
		return 1;
	for (int i = 1 + timing; i < argc; i++)
		r |= run(argv[i], timing);
	return r;
}

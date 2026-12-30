/*
 * The changed-macroblock map of av.c against the pictures themselves: decodes recordings (MRSR, as
 * capstream writes them) and fails when a macroblock changed that the map calls unchanged.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "../ppc.h"

static int differ(const struct mrs_pic *a, const struct mrs_pic *b, int x, int y)
{
	int r = 0;

	for (int j = 0; j < 16 && y * 16 + j < a->h; j++)
		r |= memcmp(a->y + (y * 16 + j) * a->sy + x * 16, b->y + (y * 16 + j) * b->sy + x * 16, 16);
	for (int j = 0; j < 8 && y * 8 + j < (a->h + 1) / 2; j++) {
		r |= memcmp(a->cb + (y * 8 + j) * a->sc + x * 8, b->cb + (y * 8 + j) * b->sc + x * 8, 8);
		r |= memcmp(a->cr + (y * 8 + j) * a->sc + x * 8, b->cr + (y * 8 + j) * b->sc + x * 8, 8);
	}
	return r != 0;
}

int main(int argc, char **argv)
{
	const struct mrs_beam none = { 0 };
	int bad = 0;

	for (int a = 1; a < argc; a++) {
		FILE *f = fopen(argv[a], "rb");
		uint8_t h[16], *buf = malloc(8 << 20), mb[8160];
		struct mrs_pic last = { 0 }, p;
		void *d = mrs_av_open();
		long n = 0, all = 0, said = 0, real = 0, missed = 0;

		if (f == NULL || d == NULL)
			return perror(argv[a]), 2;
		while (fread(h, 1, 16, f) == 16) {
			int len = h[4] << 24 | h[5] << 16 | h[6] << 8 | h[7];

			if (fread(buf, 1, len, f) != (size_t)len || mrs_av_decode(d, buf, len, 0, &p, mb, sizeof(mb), &none) < 1)
				continue;
			for (int i = 0, w = (p.w + 15) / 16; last.ref && i < w * ((p.h + 15) / 16); i++) {
				int c = differ(&p, &last, i % w, i / w);

				all++, said += mb[i], real += c, missed += c && !mb[i];
			}
			if (last.ref)
				mrs_av_unref(last.ref);
			last = p;
			n++;
		}
		printf("%-24s %4ld pictures: %5.1f%% of the macroblocks changed, %5.1f%% marked, %ld missed\n",
		    strrchr(argv[a], '/') ? strrchr(argv[a], '/') + 1 : argv[a], n, 100. * real / all, 100. * said / all, missed);
		bad |= missed != 0 || n < 2;
		mrs_av_close(d);
	}
	return bad;
}

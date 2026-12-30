#include "CX264.h"
#include <stdlib.h>
#include <string.h>

/*
 * A film of 24 pictures a second is captured 30 times: every fifth is the one before again, a bit of noise aside. In
 * blocks of 64 bytes by 16 rows, or a small change would drown in the size of the screen. A real change is seen in the
 * first blocks of what moves, so only a repeat is read to the end.
 */
bool
mrs_same(const uint8_t *a, int a_stride, const uint8_t *b, int b_stride, int bytes, int rows, int mean, int most,
    int *found_mean, int *found_most)
{
	int worst = 0, peak = 0;

	for (int y = 0; y < rows; y += 16) {
		int h = rows - y < 16 ? rows - y : 16;

		for (int x = 0; x < bytes; x += 64) {
			int w = bytes - x < 64 ? bytes - x : 64;
			uint32_t sum = 0;
			uint8_t max = 0;

			for (int j = 0; j < h; j++) {
				const uint8_t *p = a + (size_t)(y + j) * a_stride + x, *q = b + (size_t)(y + j) * b_stride + x;

				if (w == 64)
					for (int i = 0; i < 64; i++) {
						uint8_t d = p[i] > q[i] ? p[i] - q[i] : q[i] - p[i];

						sum += d;
						max = d > max ? d : max;
					}
				else
					for (int i = 0; i < w; i++) {
						uint8_t d = p[i] > q[i] ? p[i] - q[i] : q[i] - p[i];

						sum += d;
						max = d > max ? d : max;
					}
			}
			sum = sum * 16 / (w * h);
			if ((int)sum > mean || max > most)
				return false;
			worst = (int)sum > worst ? (int)sum : worst;
			peak = max > peak ? max : peak;
		}
	}
	*found_mean = worst;
	*found_most = peak;
	return true;
}

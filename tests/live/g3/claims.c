/* claims: what dcbz (claiming a line) and dcbt (fetching one ahead) cost in a row, and spread out among work that stays in
 * the L1 cache. Cycles of 233 MHz for each line, the median of many short runs, so it can run beside a film.
 * With an argument its memory loses the M bit first (hw.mrspmc.nom). */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <sys/sysctl.h>
static inline uint32_t tb(void) { uint32_t v; __asm volatile("mftb %0" : "=r"(v)); return v; }
#define W 768
static uint8_t *pic, *ref; static uint32_t hot[256]; static volatile uint32_t sink;
static int cmp(const void *a, const void *b) { return *(uint32_t *)a > *(uint32_t *)b ? 1 : -1; }
/* n steps of shifts, a load and a store that hit: about 4 cycles each */
static inline __attribute__((always_inline)) uint32_t work(uint32_t x, int n) { for (int i = 0; i < n; i++) { x = (x << 3 ^ x >> 5) + hot[x & 127]; hot[128 + (x & 127)] = x; } return x; }
enum { NONE, ROW, SPREAD, STORES };
static uint32_t run(int how, int op, int n, int at) {	/* 16 lines below each other, then the block is written or read */
	uint8_t *d = pic + at, *s = ref + at; uint32_t x = at, t = tb();
#define OP(i) do { if (op) __asm volatile("dcbt 0,%0" :: "r"(s + (i) * W)); else __asm volatile("dcbz 0,%0" :: "r"(d + (i) * W) : "memory"); } while (0)
	if (how == ROW) for (int i = 0; i < 16; i++) OP(i);
	for (int i = 0; i < 16; i++) { if (how == SPREAD) OP(i); x = work(x, n); }
	if (how != NONE) for (int i = 0; i < 16; i++) for (int k = 0; k < 32; k += 4) if (op) x += *(uint32_t *)(s + i * W + k); else *(uint32_t *)(d + i * W + k) = x;
	t = tb() - t; sink = x; return t; }
int main(int c, char **a_) {
	static uint32_t v[4][3000]; pic = (void *)(((uintptr_t)malloc(W * 640 + 4096) + 4095) & ~4095ul); ref = (void *)(((uintptr_t)malloc(W * 640 + 4096) + 4095) & ~4095ul);
	memset(pic, 1, W * 640); memset(ref, 1, W * 640); for (int i = 0; i < 256; i++) hot[i] = i * 2654435761u;
	if (c > 1) { int ok = 0; for (int b = 0; b < 2; b++) for (int o = 0; o < W * 640; o += 4096) { int va = (int)(uintptr_t)((b ? ref : pic) + o); ok += sysctlbyname("hw.mrspmc.nom", NULL, NULL, &va, 4) == 0; } printf("%d pages of %d\n", ok, W * 640 / 2048); }
	static const int amount[] = { 0, 5, 10, 20, 40, 80 };
	for (int op = 0; op < 2; op++) for (int a = 0; a < 6; a++) {
		int n = 0; for (int r = 0; r < 3; r++) for (int y = 0; y + 16 <= 600; y += 16) for (int x = 0; x < W && n < 3000; x += 32, n++) for (int h = 0; h < 4; h++)
			v[h][n] = run(h, op, amount[a], (y + 16 * h * 7) % 592 / 16 * 16 * W + x);
		double m[4]; for (int h = 0; h < 4; h++) { qsort(v[h], n, 4, cmp); m[h] = v[h][n / 2] * 14.0 / 16; }
		printf("%s work %5.0f a line: in a row %5.0f, spread %5.0f, without %5.0f more\n", op ? "dcbt+read " : "dcbz+write", m[NONE], m[ROW] - m[NONE], m[SPREAD] - m[NONE], m[STORES] - m[NONE]); }
	return 0; }

/* pmc SECS PID MS: what process PID does in user mode, for a picture of MS milliseconds of it. Every set also counts cycles. */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <time.h>
#include <sys/sysctl.h>
#include <sys/resource.h>
#define S(n) ({ uint32_t v; __asm volatile("mfspr %0," #n : "=r"(v)); v; })
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec + t.tv_nsec / 1e9; }
static struct { int s[4]; const char *n[4]; } set[] = {
	{ { 1, 2, 5, 6 }, { "", "instructions", "L1 data misses", "cycles in data table searches" } },
	{ { 1, 13, 7, 5 }, { "", "L1 castouts to L2", "L2 data misses", "L2 castouts" } },
	{ { 1, 5, 15, 8 }, { "", "L1 instruction misses", "cycles of L1 load misses", "mispredicted branches" } },
	{ { 6, 7, 6, 1 }, { "cycles in instruction table searches", "L2 instruction misses", "data TLB misses", "" } },
	{ { 7, 11, 17, 1 }, { "L2 hits", "loads and stores", "cycles waiting for LR or CR", "" } },
	{ { 12, 1, 8, 14 }, { "dispatch stalls, second branch", "", "taken branches", "cycles with two open branches" } },
	{ { 1, 16, 13, 13 }, { "", "branches guessed right", "cache instructions that hit L2", "integer operations" } },
	{ { 10, 1, 16, 5 }, { "slow loads (over 2x32 cycles)", "", "second-stream branches right", "L2 castouts" } } };
int main(int c, char **v) { double secs = atof(v[1]), ms = atof(v[3]); int pid = atoi(v[2]); setpriority(PRIO_PROCESS, 0, -20);
	enum { N = sizeof set / sizeof *set }; double sum[N][4] = { { 0 } }; int z = 0;
	if (sysctlbyname("hw.mrspmc.mark", NULL, NULL, &pid, 4)) return perror("mark"), 1;
	for (double end = now() + secs; now() < end;) for (int k = 0; k < N; k++) { int *s = set[k].s; int m1 = s[2] << 27 | s[3] << 22, m0 = 0x48000000 | 32 << 16 | s[0] << 6 | s[1];
		if (sysctlbyname("hw.mrspmc.mmcr1", NULL, NULL, &m1, 4) || sysctlbyname("hw.mrspmc.mmcr0", NULL, NULL, &m0, 4)) return perror("sysctl"), 1;
		uint32_t a[4] = { S(937), S(938), S(941), S(942) }; struct timespec w = { 0, 137000000 }; nanosleep(&w, NULL); uint32_t b[4] = { S(937), S(938), S(941), S(942) }; for (int i = 0; i < 4; i++) sum[k][i] += (uint32_t)(b[i] - a[i]); }
	sysctlbyname("hw.mrspmc.mmcr0", NULL, NULL, &z, 4);
	double pic = ms * 233.33e3; printf("a picture: %.0f k cycles\n", pic / 1e3);
	for (int k = 0; k < N; k++) { double cy = 0; for (int i = 0; i < 4; i++) if (!*set[k].n[i]) cy = sum[k][i];
		for (int i = 0; i < 4; i++) if (*set[k].n[i]) printf("%-40s %9.1f k   (%.0f M cycles seen)\n", set[k].n[i], sum[k][i] / cy * pic / 1e3, cy / 1e6); }
	return 0; }

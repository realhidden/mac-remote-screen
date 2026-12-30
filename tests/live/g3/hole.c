/* hole: spins 1.5 s and lists how long and how often the kernel took the processor away; then system counts over 8 s without it */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>
#include <sys/param.h>
#include <sys/sysctl.h>
#include <sys/resource.h>
#include <uvm/uvm_extern.h>
#include <sys/sched.h>
static inline uint32_t tb(void) { uint32_t v; __asm volatile("mftb %0" : "=r"(v)); return v; }
static void cnt(struct uvmexp_sysctl *u, uint64_t *cp) { size_t l = sizeof *u; int m[2] = { CTL_VM, VM_UVMEXP2 }; sysctl(m, 2, u, &l, NULL, 0); l = 5 * 8; sysctlbyname("kern.cp_time", cp, &l, NULL, 0); }
int main(void) { static uint32_t at[20000], len[20000]; int n = 0; setpriority(PRIO_PROCESS, 0, -20);
	double MHZ = 16.6667; uint32_t t0 = tb(), p = t0, t; for (int i = 0; i < 20000; i++) at[i] = len[i] = 1;
	t0 = p = tb(); while ((t = tb()) - t0 < 25000000) { if (t - p > 17 && n < 20000) { at[n] = p - t0; len[n++] = t - p; } p = t; }
	double sum = 0; int h[12] = { 0 }; double hs[12] = { 0 }; static const int lim[12] = { 2, 4, 6, 8, 12, 16, 24, 40, 80, 200, 1000, 1 << 30 };
	for (int i = 0; i < n; i++) { double us = len[i] / MHZ; sum += us; int k = 0; while (us > lim[k]) k++; h[k]++; hs[k] += us; }
	printf("%d holes in 1.5 s, %.1f ms together = %.2f%%\n", n, sum / 1e3, sum / 15e3); for (int k = 0; k < 12; k++) if (h[k]) printf("  up to %4d us: %5d, %.1f ms\n", lim[k] > 1e6 ? 9999 : lim[k], h[k], hs[k] / 1e3);
	for (int i = 40; i < 64 && i < n; i++) printf("%.0f+%.1f ", at[i] / MHZ, len[i] / MHZ); printf("\n");
	struct uvmexp_sysctl a, b; uint64_t c[5], d[5]; cnt(&a, c); sleep(8); cnt(&b, d);
#define D(f) printf("%-10s %8.1f a second\n", #f, (double)(b.f - a.f) / 8);
	D(faults) D(traps) D(intrs) D(swtch) D(softs) D(syscalls) double T = 0; for (int i = 0; i < 5; i++) T += d[i] - c[i]; printf("user %.1f sys %.1f intr %.1f idle %.1f %%\n", 100 * (d[0] - c[0]) / T, 100 * (d[2] - c[2]) / T, 100 * (d[3] - c[3]) / T, 100 * (d[4] - c[4]) / T); return 0; }

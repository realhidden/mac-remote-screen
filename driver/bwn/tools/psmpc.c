/*
 * psmpc BAR0|RESOURCE0-PATH NSAMP [MASK] - sample the d11 PSM program counter.
 *
 * MMIO 0x154 is psmdebug: wl's wlc_dump_ucode_fatal reads it 64 times in
 * a row (with phydebug 0x158 and the branch-condition register 0x490) to
 * show where the ucode is running.  This reads it NSAMP times as fast as
 * the bus allows (no MAC suspend, read-only) and prints the first raw
 * words plus a histogram of (value & MASK) - default 0x1fff, enough for
 * ucode42's 0x152b instructions.  Run it across a TX window and diff it
 * against an idle run to see which ucode paths a driver frame takes.
 *
 * psmpc BAR0 NSAMP trace [NWIN] - instead, run-length encode the
 * phydebug word and print the transitions around the first NWIN
 * (default 8) onsets of PDBG_TXF (bit 2, "MAC instructs the PHY to
 * transmit"), to see what the PHY state was right before and after.
 *
 * psmpc BAR0 NSAMP phyctl - while phydebug shows TXF, histogram the TX
 * engine's PHY control words TXE0_PHYCTL/PHYCTL1/PHYCTL2 (MMIO 0x50c/
 * 0x514/0x516): what the PHY is actually handed for each try.
 *
 * psmpc BAR0 NSAMP txe [BASE] - for every register BASE..BASE+0x3e (default
 * 0x500, the TX engine), list
 * the distinct values seen while phydebug shows TXF versus while it does
 * not, and print the registers whose TXF set differs from the idle set.
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>

#define NPC	0x2000
#define NDBG	64

static unsigned hist[NPC];
static uint32_t dbgval[NDBG];	/* distinct phydebug (0x158) values seen */
static unsigned dbgcnt[NDBG], ndbg;

#define NRUN	(1 << 20)

static uint32_t runval[NRUN];	/* trace mode: phydebug runs */
static unsigned runlen[NRUN];

static int trace(volatile uint8_t *bar, unsigned long n, int nwin)
{
	unsigned long i, nrun = 0;
	uint32_t prev = ~0u;

	for (i = 0; i < n && nrun < NRUN; i++) {
		uint32_t d = *(volatile uint32_t *)(bar + 0x158);

		if (d != prev) {
			runval[nrun] = d;
			runlen[nrun++] = 0;
			prev = d;
		}
		runlen[nrun - 1]++;
	}
	printf("runs %lu over %lu samples\n", nrun, i);
	for (i = 1; i < nrun && nwin > 0; i++) {
		unsigned long a, b;

		if (!(runval[i] & 4) || (runval[i - 1] & 4))
			continue;
		a = i > 6 ? i - 6 : 0;
		b = i + 10 < nrun ? i + 10 : nrun;
		printf("txf@%lu:", i);
		for (; a < b; a++)
			printf(" %x*%u", runval[a], runlen[a]);
		printf("\n");
		nwin--;
	}
	return 0;
}

static uint64_t ctlval[NDBG];	/* phyctl mode: distinct (0x50c,0x514,0x516) */
static unsigned ctlcnt[NDBG], nctl;

static int phyctl(volatile uint8_t *bar, unsigned long n)
{
	unsigned long i, txf = 0;
	unsigned k;

	for (i = 0; i < n; i++) {
		uint64_t v;

		if (!(*(volatile uint32_t *)(bar + 0x158) & 4))
			continue;
		txf++;
		v = (uint64_t)*(volatile uint16_t *)(bar + 0x50c) << 32 |
		    (uint64_t)*(volatile uint16_t *)(bar + 0x514) << 16 |
		    *(volatile uint16_t *)(bar + 0x516);
		for (k = 0; k < nctl && ctlval[k] != v; k++)
			;
		if (k == nctl && nctl < NDBG)
			ctlval[nctl++] = v;
		if (k < NDBG)
			ctlcnt[k]++;
	}
	printf("txf samples %lu of %lu\n", txf, n);
	for (k = 0; k < nctl; k++)
		printf("phyctl %04x phyctl1 %04x phyctl2 %04x  %u\n",
		    (unsigned)(ctlval[k] >> 32), (unsigned)(ctlval[k] >> 16) & 0xffff,
		    (unsigned)ctlval[k] & 0xffff, ctlcnt[k]);
	return 0;
}

#define NTXE	32
#define NVAL	8

struct vset {
	uint16_t v[NVAL];
	unsigned n[NVAL], cnt;
};
static struct vset vs[2][NTXE];	/* [0] idle, [1] TXF */

static void vadd(struct vset *s, uint16_t v)
{
	unsigned k;

	for (k = 0; k < s->cnt && s->v[k] != v; k++)
		;
	if (k == s->cnt && s->cnt < NVAL)
		s->v[s->cnt++] = v;
	if (k < s->cnt)
		s->n[k]++;
}

static int txe(volatile uint8_t *bar, unsigned long n, unsigned base)
{
	unsigned long i;
	unsigned r, k, j;

	for (i = 0; i < n; i++) {
		int t = (*(volatile uint32_t *)(bar + 0x158) & 4) != 0;

		for (r = 0; r < NTXE; r++)
			vadd(&vs[t][r], *(volatile uint16_t *)(bar + base + 2 * r));
	}
	for (r = 0; r < NTXE; r++) {
		int diff = vs[1][r].cnt != vs[0][r].cnt;

		for (k = 0; k < vs[1][r].cnt && !diff; k++) {
			for (j = 0; j < vs[0][r].cnt && vs[0][r].v[j] != vs[1][r].v[k]; j++)
				;
			diff = j == vs[0][r].cnt;
		}
		printf("%03x %s idle:", base + 2 * r, diff ? "DIFF" : "same");
		for (k = 0; k < vs[0][r].cnt; k++)
			printf(" %04x*%u", vs[0][r].v[k], vs[0][r].n[k]);
		printf(" | txf:");
		for (k = 0; k < vs[1][r].cnt; k++)
			printf(" %04x*%u", vs[1][r].v[k], vs[1][r].n[k]);
		printf("\n");
	}
	return 0;
}

/* pcf: histogram the PSM PC (0x154) and BRC (0x490) only while phydebug shows TXF. */
static int pcf(volatile uint8_t *bar, unsigned long n)
{
	unsigned long i, txf = 0;
	static unsigned brc[0x10000 / 16];

	for (i = 0; i < n; i++) {
		if (!(*(volatile uint32_t *)(bar + 0x158) & 4))
			continue;
		txf++;
		hist[*(volatile uint32_t *)(bar + 0x154) & (NPC - 1)]++;
		brc[*(volatile uint16_t *)(bar + 0x490) >> 4]++;
	}
	printf("txf samples %lu\n", txf);
	for (i = 0; i < NPC; i++)
		if (hist[i] > txf / 200)
			printf("pc %03lx %u\n", i, hist[i]);
	for (i = 0; i < 0x10000 / 16; i++)
		if (brc[i] > txf / 100)
			printf("brc %04lx-%04lx %u\n", i * 16, i * 16 + 15, brc[i]);
	return 0;
}

int main(int argc, char **argv)
{
	volatile uint8_t *bar;
	unsigned long long base;
	unsigned long n, i, mask = 0x1fff;
	int fd;

	if (argc < 3) {
		fprintf(stderr, "usage: %s BAR0 NSAMP [MASK]\n", argv[0]);
		return 2;
	}
	if (argv[1][0] != '/')
		base = strtoull(argv[1], 0, 0);
	else
		base = 0;	/* a path: PCI resource0 (Linux sysfs) */
	n = strtoul(argv[2], 0, 0);
	if (argc > 3 && strcmp(argv[3], "trace") != 0 &&
	    strcmp(argv[3], "phyctl") != 0 && strcmp(argv[3], "txe") != 0 && strcmp(argv[3], "pcf") != 0)
		mask = strtoul(argv[3], 0, 0) & (NPC - 1);
	fd = open(argv[1][0] == '/' ? argv[1] : "/dev/mem", argv[1][0] == '/' ? O_RDWR : O_RDONLY);
	if (fd < 0) {
		perror(argv[1][0] == '/' ? argv[1] : "/dev/mem");
		return 1;
	}
	bar = mmap(0, 0x1000, PROT_READ, MAP_SHARED, fd, (off_t)base);
	if (bar == MAP_FAILED) {
		perror("mmap");
		return 1;
	}
	if (argc > 3 && strcmp(argv[3], "trace") == 0)
		return trace(bar, n, argc > 4 ? atoi(argv[4]) : 8);
	if (argc > 3 && strcmp(argv[3], "phyctl") == 0)
		return phyctl(bar, n);
	if (argc > 3 && strcmp(argv[3], "pcf") == 0)
		return pcf(bar, n);
	if (argc > 3 && strcmp(argv[3], "txe") == 0)
		return txe(bar, n, argc > 4 ? strtoul(argv[4], 0, 0) : 0x500);
	printf("raw:");
	for (i = 0; i < n; i++) {
		uint32_t v = *(volatile uint32_t *)(bar + 0x154);

		uint32_t d = *(volatile uint32_t *)(bar + 0x158);
		unsigned k;

		if (i < 8)
			printf(" %08x", v);
		hist[v & mask]++;
		for (k = 0; k < ndbg && dbgval[k] != d; k++)
			;
		if (k == ndbg && ndbg < NDBG)
			dbgval[ndbg++] = d;
		if (k < NDBG)
			dbgcnt[k]++;
	}
	for (i = 0; i < ndbg; i++)
		printf("phydebug %08x %u\n", dbgval[i], dbgcnt[i]);
	printf("\nbrc 0x%04x txe0ctl 0x%04x phydebug 0x%08x\n",
	    *(volatile uint16_t *)(bar + 0x490),
	    *(volatile uint16_t *)(bar + 0x500),
	    *(volatile uint32_t *)(bar + 0x158));
	for (i = 0; i < NPC; i++)
		if (hist[i])
			printf("%03lx %u\n", i, hist[i]);
	return 0;
}

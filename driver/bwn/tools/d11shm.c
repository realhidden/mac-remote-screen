/*
 * d11shm BAR0 [SECS] - read the ucode macstat counters from d11 shared
 * memory (SHM routing 1) and print one snapshot, or two snapshots SECS
 * apart with deltas.  The rev-40+ macstat block lives at SHM byte 0xE0
 * (= control word 0x38 in 4-byte slots); every counter is 16 bits and
 * wraps.  No MAC suspend needed: the ucode keeps counting and the SHM
 * window is a plain select-then-read.
 *
 * The counter order (wl d11.h macstat_t, corerev >= 40 - txallfrm first,
 * txfunfl[6] + txfbw + PAD where the older cores had txfunfl[8], then the
 * rx block with rxbadfcs/rxbadplcp/rxcrsglitch/rxstrt consecutive):
 * txallfrm is the layout sanity check - it must track the driver's
 * "tx queued" stat (~2-3/s while scanning).
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/mman.h>

static volatile uint8_t *bar;

static uint16_t shm_read16(uint32_t byteoff)
{
	/* select: routing 1 (shared) << 16 | word offset; byte 0xE0 -> 0x38 */
	uint32_t word = byteoff >> 2;

	*(volatile uint32_t *)(bar + 0x160) = (1u << 16) | word;
	(void)*(volatile uint16_t *)(bar + 0x160);
	if (byteoff & 2)
		return *(volatile uint16_t *)(bar + 0x166);
	return *(volatile uint16_t *)(bar + 0x164);
}

static const char *names[] = {
	"txallfrm",   "txrtsfrm",   "txctsfrm",   "txackfrm",
	"txdnlfrm",   "txbcnfrm",   "txfunfl0",   "txfunfl1",
	"txfunfl2",   "txfunfl3",   "txfunfl4",   "txfunfl5",
	"txfbw",      "pad13",      "txtplunfl",  "txphyerr",
	"pktrxdu",    "pktrxdm",    "rxfrmtoolong", "rxfrmtooshrt",
	"rxinvmachdr", "rxbadfcs", "rxbadplcp",  "rxcrsglitch",
	"rxstrt",     "rxdfrmu",    "rxmfrmu",    "rxcfrmu",
	"rxrtsu",     "rxctsu",     "rxacku",     "rxdfrmo",
	"rxmfro",     "rxcfro",     "rxrtso",     "rxctso",
	"rxdfrmm",    "rxmfrmm",    "rxcfrmm",    "rxbeaconmbss",
	"rxdfrmobss", "rxbeaconobss", "rxrsptmout", "bcntxcancl",
	"pad44",      "rxf0ovfl",   "rxf1ovfl",   "rxf2ovfl",
};
#define N (int)(sizeof(names) / sizeof(names[0]))

int main(int argc, char **argv)
{
	unsigned long long base;
	uint16_t a[N], b[N];
	int i, reps = 1, secs = 10;
	int fd;

	if (argc < 2) {
		fprintf(stderr, "usage: %s BAR0 [secs-between-snapshots]\n",
		    argv[0]);
		return 1;
	}
	base = strtoull(argv[1], 0, 0);
	if (argc > 2) {
		secs = atoi(argv[2]);
		reps = 2;
	}
	fd = open("/dev/mem", O_RDWR);
	if (fd < 0) {
		perror("/dev/mem");
		return 1;
	}
	bar = mmap(0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, fd,
	    (off_t)base);
	if (bar == MAP_FAILED) {
		perror("mmap");
		return 1;
	}

	for (int r = 0; r < reps; r++) {
		if (r)
			sleep(secs);
		uint16_t *cur = r ? b : a;
		for (i = 0; i < N; i++)
			cur[i] = shm_read16(0xe0 + 2 * i);
		if (r == 0 && reps == 1) {
			for (i = 0; i < N; i++)
				printf("%-13s %6u\n", names[i], a[i]);
			return 0;
		}
		if (r == 0)
			continue;
		printf("%-13s %8s %8s\n", "counter", "start", "delta");
		for (i = 0; i < N; i++) {
			unsigned d = (uint16_t)(b[i] - a[i]);
			/* print everything that moved, plus the anchors */
			if (d || i == 0 || strstr(names[i], "badfcs") ||
			    strstr(names[i], "rxstrt") ||
			    strstr(names[i], "glitch"))
				printf("%-13s %8u %8u\n", names[i], a[i], d);
		}
	}
	return 0;
}

/*
 * d11txstate BAR0 [N] - snapshot the TX-side MMIO state without touching the
 * MAC.  Needed because the driver reports tx queued climbing while ucode
 * txallfrm climbs too, yet no TX status completion ever arrives: the question
 * is whether the DMA64 engine 1 (TX) is enabled and where its index sits
 * relative to the ring base the driver programmed.
 *
 * Read-only on purpose: suspending the MAC around an access would perturb
 * exactly the state being measured.
 *
 * The DMA64 engine windows are BAR0 + 0x200 (engine 0) and BAR0 + 0x240
 * (engine 1 = TX on b43/lp-pci).  Generic MMIO at 0x128/0x12c (IRQ reason /
 * mask), 0x170..0x17c (XMITSTAT_0..3) and the per-engine DMA reasons.
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>
#include <sys/mman.h>

static volatile uint32_t *bar;

static uint32_t rd(uint32_t off)
{
	return *(volatile uint32_t *)(bar + off);
}

static void dump_engine(const char *name, uint32_t base)
{
	static const char *stat[4] = { "DISABLED", "ENABLED", "IDLEWAIT", "STOPPED" };
	uint32_t ctl = rd(base + 0x00);
	uint32_t idx = rd(base + 0x04);
	uint32_t lo = rd(base + 0x08);
	uint32_t hi = rd(base + 0x0c);
	uint32_t st = rd(base + 0x10);
	uint32_t err = rd(base + 0x14);
	uint32_t s = st & 0x3;

	printf("%s ctl %08x index %08x ring %08x_%08x status %08x (%s) error %08x\n",
	    name, ctl, idx, hi, lo, st, stat[s], err);
}

int main(int argc, char **argv)
{
	unsigned long long base;
	int fd, reps = 1, secs = 5, i;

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
	bar = mmap(0, 0x2000, PROT_READ, MAP_SHARED, fd, (off_t)base);
	if (bar == MAP_FAILED) {
		perror("mmap");
		return 1;
	}

	for (i = 0; i < reps; i++) {
		if (i)
			sleep(secs);
		printf("--- t+%d s ---\n", i ? secs : 0);
		printf("IRQ reason %08x mask %08x\n", rd(0x128), rd(0x12c));
		printf("DMA reasons %08x %08x %08x %08x %08x %08x\n",
		    rd(0x20), rd(0x28), rd(0x30), rd(0x38), rd(0x40), rd(0x48));
		printf("XMITSTAT %08x %08x %08x %08x\n",
		    rd(0x170), rd(0x174), rd(0x178), rd(0x17c));
		dump_engine("TX ", 0x240);
		dump_engine("RX0", 0x200);
	}
	return 0;
}

/*
 * phytxf BAR0 FIRST LAST SECS [K] - read AC-PHY registers FIRST..LAST while
 * phydebug (MMIO 0x158) shows TXF (bit 2, "MAC instructs the PHY to
 * transmit"), K registers per TXF window (default 24), and the same
 * registers again right after the window ends.  Prints "reg txf idle" for
 * every register read in both states; run `grep` for lines whose two
 * values differ.  What changes inside the window is what the PHY does (or
 * is told to do) when the MAC asks for a transmission.
 *
 * Needs TX traffic while it runs (wpa_cli reassociate).  Registers 0x00d-
 * 0x012 are skipped (table ports advance on read).  Stops after SECS
 * seconds or when the range is covered.
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <sys/mman.h>

static volatile uint8_t *bar;

static uint16_t phyrd(unsigned r)
{
	*(volatile uint16_t *)(bar + 0x3fc) = r;
	(void)*(volatile uint16_t *)(bar + 0x3fc);
	return *(volatile uint16_t *)(bar + 0x3fe);
}

static int txf(void)
{
	return (*(volatile uint32_t *)(bar + 0x158) & 4) != 0;
}

int main(int argc, char **argv)
{
	unsigned long long base;
	unsigned first, last, r, k, kmax = 24, n, i;
	unsigned regs[4096];
	uint16_t tv[64], iv[64];
	time_t end;
	unsigned done = 0, windows = 0, aborted = 0;
	int fd;

	if (argc < 5) {
		fprintf(stderr, "usage: %s BAR0 FIRST LAST SECS [K]\n", argv[0]);
		return 2;
	}
	base = argv[1][0] == '/' ? 0 : strtoull(argv[1], 0, 0);	/* or a resource0 path */
	first = strtoul(argv[2], 0, 0);
	last = strtoul(argv[3], 0, 0);
	end = time(0) + atoi(argv[4]);
	if (argc > 5)
		kmax = strtoul(argv[5], 0, 0) & 63;
	fd = open(argv[1][0] == '/' ? argv[1] : "/dev/mem", O_RDWR);
	if (fd < 0) {
		perror(argv[1][0] == '/' ? argv[1] : "/dev/mem");
		return 1;
	}
	bar = mmap(0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)base);
	if (bar == MAP_FAILED) {
		perror("mmap");
		return 1;
	}
	n = 0;
	for (r = first; r <= last && n < 4096; r++)
		if (r < 0x00d || r > 0x012)
			regs[n++] = r;
	while (done < n && time(0) < end) {
		while (!txf())
			if (time(0) >= end)
				goto out;
		for (k = 0; k < kmax && done + k < n; k++) {
			tv[k] = phyrd(regs[done + k]);
			if (!txf())
				break;	/* window closed; this read is idle */
		}
		if (k == 0)
			continue;
		if (k < kmax && done + k < n)
			aborted++;
		windows++;
		while (txf())
			;
		for (i = 0; i < k; i++)
			iv[i] = phyrd(regs[done + i]);
		for (i = 0; i < k; i++)
			printf("%03x %04x %04x%s\n", regs[done + i], tv[i], iv[i],
			    tv[i] != iv[i] ? " *" : "");
		done += k;
	}
out:
	fprintf(stderr, "read %u of %u regs in %u windows (%u cut short)\n",
	    done, n, windows, aborted);
	return 0;
}

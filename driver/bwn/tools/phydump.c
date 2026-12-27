/*
 * phydump BAR0 [FIRST LAST] - print every AC-PHY register FIRST..LAST
 * (default 0x000..0xfff) as "reg value" lines, for diffing against the
 * same dump taken under wl (tools/wlbox-dump.py phydump).  Reads go through
 * the 0x3fc/0x3fe window with no MAC suspend; the table access ports
 * 0x00d-0x012 are skipped because reading TableDataLo/Hi advances the
 * shared table offset.
 */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mman.h>

int main(int argc, char **argv)
{
	volatile uint8_t *bar;
	unsigned long long base;
	unsigned first = 0, last = 0xfff, r;
	int fd;

	if (argc < 2) {
		fprintf(stderr, "usage: %s BAR0 [FIRST LAST]\n", argv[0]);
		return 2;
	}
	base = argv[1][0] == '/' ? 0 : strtoull(argv[1], 0, 0);
	if (argc > 3) {
		first = strtoul(argv[2], 0, 0);
		last = strtoul(argv[3], 0, 0);
	}
	fd = open(argv[1][0] == '/' ? argv[1] : "/dev/mem", O_RDWR);
	if (fd < 0) {
		perror("/dev/mem");
		return 1;
	}
	bar = mmap(0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)base);
	if (bar == MAP_FAILED) {
		perror("mmap");
		return 1;
	}
	for (r = first; r <= last; r++) {
		if (r >= 0x00d && r <= 0x012)
			continue;
		*(volatile uint16_t *)(bar + 0x3fc) = r;
		(void)*(volatile uint16_t *)(bar + 0x3fc);
		printf("%03x %04x\n", r, *(volatile uint16_t *)(bar + 0x3fe));
	}
	return 0;
}

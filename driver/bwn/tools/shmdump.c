/*
 * shmdump BAR0 [BYTES] - dump the d11 SHM data bank (routing 1, the
 * B43_SHM_SHARED bank d11shm reads) from byte 0 to BYTES
 * (default 0x4000) as "byteoff word" lines.  No MAC suspend; the
 * select-then-read window races the ucode only in the sense that each
 * word is a separate snapshot.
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
	unsigned bytes = 0x4000, off;
	int fd;

	if (argc < 2) {
		fprintf(stderr, "usage: %s BAR0 [BYTES]\n", argv[0]);
		return 2;
	}
	base = argv[1][0] == '/' ? 0 : strtoull(argv[1], 0, 0);
	if (argc > 2)
		bytes = strtoul(argv[2], 0, 0);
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
	for (off = 0; off < bytes; off += 4) {
		uint32_t w;

		*(volatile uint32_t *)(bar + 0x160) = (1u << 16) | (off >> 2);
		(void)*(volatile uint32_t *)(bar + 0x160);
		w = *(volatile uint32_t *)(bar + 0x164);
		printf("%04x %04x\n%04x %04x\n", off, w & 0xffff, off + 2, w >> 16);
	}
	return 0;
}

/* mmio32w PHYS VALUE: one 32-bit volatile write to physical address PHYS via /dev/mem, then read back. */
#include <sys/mman.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
int main(int argc, char **argv) {
	if (argc < 3) { fprintf(stderr, "usage: mmio32w phys value\n"); return 2; }
	unsigned long long pa = strtoull(argv[1], 0, 0); uint32_t v = (uint32_t)strtoul(argv[2], 0, 0);
	int fd = open("/dev/mem", O_RDWR); if (fd < 0) { perror("open"); return 1; }
	unsigned long long base = pa & ~0xfffULL; size_t off = pa - base;
	volatile uint32_t *p = mmap(0, 0x1000, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)base);
	if (p == MAP_FAILED) { perror("mmap"); return 1; }
	p[off / 4] = v;
	printf("0x%llx <- 0x%08x, reads 0x%08x\n", pa, v, p[off / 4]);
	return 0;
}

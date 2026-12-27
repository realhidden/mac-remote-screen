/* mmio32 PHYS COUNT: COUNT 32-bit volatile reads from physical address PHYS via /dev/mem. */
#include <sys/mman.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
int main(int argc, char **argv) {
	if (argc < 3) { fprintf(stderr, "usage: mmio32 phys count\n"); return 2; }
	unsigned long long pa = strtoull(argv[1], 0, 0); int n = atoi(argv[2]);
	int fd = open("/dev/mem", O_RDONLY); if (fd < 0) { perror("open"); return 1; }
	unsigned long long base = pa & ~0xfffULL; size_t off = pa - base;
	volatile uint32_t *p = mmap(0, 0x1000, PROT_READ, MAP_SHARED, fd, (off_t)base);
	if (p == MAP_FAILED) { perror("mmap"); return 1; }
	for (int i = 0; i < n; i++) { printf("0x%llx: 0x%08x\n", pa + 4 * i, p[off / 4 + i]); fflush(stdout); }
	return 0;
}

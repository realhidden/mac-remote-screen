/* pcicfg32w BUS DEV FN REG VALUE: 32-bit PCI config write via /dev/pci0. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <dev/pci/pciio.h>

int main(int argc, char **argv) {
	if (argc < 6) { fprintf(stderr, "usage: pcicfg32w bus dev fn reg value\n"); return 2; }
	struct pciio_bdf_cfgreg io;
	io.bus = strtoul(argv[1], 0, 0);
	io.device = strtoul(argv[2], 0, 0);
	io.function = strtoul(argv[3], 0, 0);
	io.cfgreg.reg = strtoul(argv[4], 0, 0);
	uint32_t v = (uint32_t)strtoul(argv[5], 0, 0);
	io.cfgreg.val = v;
	int fd = open("/dev/pci0", O_RDWR);
	if (fd < 0) { perror("open /dev/pci0"); return 1; }
	if (ioctl(fd, PCI_IOC_BDF_CFGWRITE, &io) < 0) { perror("cfgwrite"); return 1; }
	io.cfgreg.val = 0;
	if (ioctl(fd, PCI_IOC_BDF_CFGREAD, &io) < 0) { perror("cfgread"); return 1; }
	printf("b%d d%d f%d reg 0x%x <- 0x%08x, reads 0x%08x\n", io.bus,
	    io.device, io.function, io.cfgreg.reg, v, io.cfgreg.val);
	return 0;
}

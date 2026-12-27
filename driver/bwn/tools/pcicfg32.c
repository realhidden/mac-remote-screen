/* pcicfg32 BUS DEV FN REG: 32-bit PCI config read via /dev/pci0. */
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <dev/pci/pciio.h>

int main(int argc, char **argv) {
	if (argc < 5) { fprintf(stderr, "usage: pcicfg32 bus dev fn reg\n"); return 2; }
	struct pciio_bdf_cfgreg io;
	io.bus = strtoul(argv[1], 0, 0);
	io.device = strtoul(argv[2], 0, 0);
	io.function = strtoul(argv[3], 0, 0);
	io.cfgreg.reg = strtoul(argv[4], 0, 0);
	int fd = open("/dev/pci0", O_RDONLY);
	if (fd < 0) { perror("open /dev/pci0"); return 1; }
	if (ioctl(fd, PCI_IOC_BDF_CFGREAD, &io) < 0) { perror("cfgread"); return 1; }
	printf("b%d d%d f%d reg 0x%x = 0x%08x\n", io.bus, io.device,
	    io.function, io.cfgreg.reg, io.cfgreg.val);
	return 0;
}

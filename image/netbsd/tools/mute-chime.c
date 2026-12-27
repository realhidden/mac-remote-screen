/*
 * mute-chime - silence the startup chime on an Intel Mac from NetBSD.
 *
 * Apple firmware plays the chime unless the NVRAM variable
 * SystemAudioVolume (vendor 7C436110-AB2A-4BBB-A880-FE41995C9F82) holds
 * 0x80 - the same byte `nvram SystemAudioVolume=%80` writes under macOS.
 *
 *   mute-chime          show the current value
 *   mute-chime -w       write 0x80 (mute)
 *   mute-chime -u       delete it (the firmware default chime returns)
 */
#include <sys/efiio.h>
#include <sys/ioctl.h>

#include <err.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <uuid.h>

#define APPLE_BOOT_GUID	"7c436110-ab2a-4bbb-a880-fe41995c9f82"
#define ATTR_NV_BS_RT	0x7

static void
fill(struct efi_var_ioc *ev, uint16_t *name, size_t nlen)
{
	const char *n = "SystemAudioVolume";
	uint32_t status;
	size_t i;

	for (i = 0; i < nlen - 1 && n[i]; i++)
		name[i] = (uint16_t)n[i];
	name[i] = 0;
	memset(ev, 0, sizeof(*ev));
	ev->name = name;
	ev->namesize = (i + 1) * sizeof(uint16_t);
	uuid_from_string(APPLE_BOOT_GUID, &ev->vendor, &status);
	if (status != uuid_s_ok)
		errx(1, "bad GUID");
}

int
main(int argc, char **argv)
{
	struct efi_var_ioc ev;
	uint16_t name[32];
	uint8_t data[16];
	int fd, ch, wr = 0, del = 0;

	while ((ch = getopt(argc, argv, "wu")) != -1)
		switch (ch) {
		case 'w': wr = 1; break;
		case 'u': del = 1; break;
		default:
			fprintf(stderr, "usage: mute-chime [-w | -u]\n");
			return 2;
		}
	if ((fd = open("/dev/efi", O_RDWR)) == -1)
		err(1, "/dev/efi");

	fill(&ev, name, __arraycount(name));
	ev.data = data;
	ev.datasize = sizeof(data);
	if (ioctl(fd, EFIIOC_VAR_GET, &ev) == -1)
		printf("SystemAudioVolume: not set (%s)\n", strerror(errno));
	else
		printf("SystemAudioVolume: attr 0x%x, %zu byte(s), value 0x%02x%s\n",
		    ev.attrib, ev.datasize, data[0],
		    (data[0] & 0x80) ? " (muted)" : "");

	if (wr || del) {
		fill(&ev, name, __arraycount(name));
		data[0] = 0x80;
		ev.attrib = ATTR_NV_BS_RT;
		ev.data = data;
		ev.datasize = del ? 0 : 1;	/* size 0 deletes */
		if (ioctl(fd, EFIIOC_VAR_SET, &ev) == -1)
			err(1, "EFIIOC_VAR_SET");
		printf("SystemAudioVolume: %s\n", del ? "deleted" : "set to 0x80");
	}
	close(fd);
	return 0;
}

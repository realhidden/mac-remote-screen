/*
 * efinetload: the kernel and its root from the Mac app over the network, for a Mac started
 * with N or from the Option key's network volume.
 *
 * The app sends this loader over TFTP and fills in `where` on the way: its own address and the
 * one the firmware got for this machine. So there is no DHCP here and nothing to configure.
 * Files come in blocks over UDP; the server (server/Sources/NetBoot) keeps no state:
 *
 *   request   "MRSG", u32 first block, u32 how many, file name, NUL
 *   reply     "MRSD", u32 block, u32 size of the file (~0: no such file), up to 1024 bytes
 *
 * All big-endian. A lost block is asked for again, with everything after it.
 */
#include <lib/libsa/stand.h>
#include <lib/libsa/net.h>
#include <lib/libsa/netif.h>
#include <efi.h>
#include <efilib.h>
#include "efiboot.h"
#include <bootinfo.h>
#include "devopen.h"
#include "efifs.h"

#define PORT	4969
#define BLOCK	1024
#define BURST	16

/* server/Sources/NetBoot/Loader.swift looks for the text before the first digit. */
static volatile const char where[] __used = "MRSNETBOOT server=000.000.000.000 client=000.000.000.000";

static struct in_addr
address(size_t at)
{
	struct in_addr a;
	uint32_t v = 0;
	int i;

	for (i = 0; i < 4; i++, at += 4)
		v = v << 8 | (((where[at] - '0') * 100 + (where[at + 1] - '0') * 10 + (where[at + 2] - '0')) & 0xff);
	a.s_addr = htonl(v);
	return a;
}

int
efinet_wanted(void)
{
	return address(18).s_addr != 0;
}

static int
fetch(struct iodesc *d, const char *name, struct efifs_netfile *nf)
{
	static struct {
		u_char header[UDP_TOTAL_HEADER_SIZE];
		uint32_t w[3];
		char data[BLOCK];
	} __packed __aligned(4) out, in;
	uint32_t next = 0, burst = BURST, blocks = 1, size = 0;
	size_t len = strlen(name) + 1;
	UINT8 *p = NULL;
	int quiet = 0;
	ssize_t n;

	memset(nf, 0, sizeof(*nf));
	strlcpy(nf->name, name, sizeof(nf->name));
	while (next < blocks) {
		uint32_t end = next + burst;

		out.w[0] = htonl(0x4d525347);	/* MRSG */
		out.w[1] = htonl(next);
		out.w[2] = htonl(burst);
		memcpy(out.data, name, len);
		if (sendudp(d, out.w, sizeof(out.w) + len) == -1)
			printf("net: send failed\n");
		while (next < end && next < blocks) {
			n = readudp(d, in.w, sizeof(in.w) + BLOCK, 1);
			if (n < (ssize_t)sizeof(in.w)) {
				/* Nothing for a second: a slow network card loses long bursts. */
				if (++quiet > 20)
					return ETIMEDOUT;
				if (burst > 1)
					burst /= 2;
				break;
			}
			if (in.w[0] != htonl(0x4d525344) || ntohl(in.w[1]) != next)
				continue;	/* late, or after a lost one: the timeout asks again */
			if (p == NULL) {
				size = ntohl(in.w[2]);
				if (size == ~0U || size == 0)
					return ENOENT;
				blocks = howmany(size, BLOCK);
				nf->pages = EFI_SIZE_TO_PAGES((UINT64)blocks * BLOCK);
				if (EFI_ERROR(uefi_call_wrapper(BS->AllocatePages, 4, AllocateAnyPages,
				    EfiLoaderData, nf->pages, &nf->data)))
					return ENOMEM;
				p = (UINT8 *)(uintptr_t)nf->data;
			}
			memcpy(p + (size_t)next * BLOCK, in.data, n - sizeof(in.w));
			next++;
			quiet = 0;
			if (next % 2048 == 0)
				printf("\r%s: %u of %u MB ", name, next / 1024, blocks / 1024);
		}
	}
	nf->size = size;
	printf("\r%s: %u MB        \n", name, blocks / 1024);
	return 0;
}

/* Get both files, then let go of the network card: it must not write to memory any more. */
int
efinet_load(const char *kernel, const char *root)
{
	struct devdesc dev;
	struct iodesc *d = NULL;
	int unit, sock = -1, error;

	printf("Starting from MacRemoteScreen on the network\n");
	memset(&dev, 0, sizeof(dev));
	strlcpy(dev.d_name, "net", sizeof(dev.d_name));
	unit = efi_net_get_booted_interface_unit();
	dev.d_unit = unit < 0 ? 0 : unit;
	if ((sock = netif_open(&dev)) < 0 || (d = socktodesc(sock)) == NULL) {
		printf("net: no network card\n");
		return ENXIO;
	}
	myip = address(41);
	netmask = 0;			/* the server is always on this very network */
	d->myip = myip;
	d->destip = address(18);
	d->myport = htons(4970);
	d->destport = htons(PORT);
	if ((error = fetch(d, kernel, &efifs_net[0])) == 0)
		error = fetch(d, root, &efifs_net[1]);
	netif_close(sock);
	if (error)
		printf("net: %s\n", error == ENOENT ? "the Mac app has no system for this Mac" : "no answer from the Mac app");
	return error;
}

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
 * All big-endian. A lost block is asked for again, with everything after it. When the Mac app goes
 * quiet (a cable, a switch that is still learning, the app restarted), it goes on from where it was
 * once the app is back: there is nothing else this machine could do meanwhile.
 */
#include <sys/types.h>
#include <sys/socket.h>
#include <net/if.h>
#include <net/if_ether.h>
#include <netinet/in.h>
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
#define RESTART	45	/* seconds of silence before the network card is started anew: longer than
			   a switch takes to let a new link through */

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

static int sock = -1;

static satime_t
since(satime_t t)
{
	satime_t now = getsecs();

	return now < t ? 0 : now - t;		/* the clock may be set back */
}

static struct iodesc *
card_start(void)
{
	struct devdesc dev;
	struct iodesc *d;
	int unit;

	if (sock >= 0)
		netif_close(sock);
	memset(&dev, 0, sizeof(dev));
	strlcpy(dev.d_name, "net", sizeof(dev.d_name));
	unit = efi_net_get_booted_interface_unit();
	dev.d_unit = unit < 0 ? 0 : unit;
	if ((sock = netif_open(&dev)) < 0 || (d = socktodesc(sock)) == NULL)
		return NULL;
	myip = address(41);
	netmask = 0;			/* the server is always on this very network */
	d->myip = myip;
	d->destip = address(18);
	d->myport = htons(4970);
	d->destport = htons(PORT);
	return d;
}

/* Does the Mac answer at all? libsa's own question (arpwhohas) panics when it does not. */
static int
is_there(struct iodesc *d)
{
	static struct {
		struct ether_header eh;
		struct {
			uint16_t arp_hrd, arp_pro;
			uint8_t arp_hln, arp_pln;
			uint16_t arp_op;
			u_char arp_sha[6], arp_spa[4], arp_tha[6], arp_tpa[4];
		} __packed arp;
		u_char pad[24];
	} __packed __aligned(4) out, in;
	satime_t asked;
	u_int16_t type;

	memset(&out, 0, sizeof(out));
	out.arp.arp_hrd = htons(ARPHRD_ETHER);
	out.arp.arp_pro = htons(ETHERTYPE_IP);
	out.arp.arp_hln = sizeof(out.arp.arp_sha);
	out.arp.arp_pln = sizeof(out.arp.arp_spa);
	out.arp.arp_op = htons(ARPOP_REQUEST);
	memcpy(out.arp.arp_sha, d->myea, sizeof(out.arp.arp_sha));
	memcpy(out.arp.arp_spa, &d->myip, sizeof(out.arp.arp_spa));
	memcpy(out.arp.arp_tpa, &d->destip, sizeof(out.arp.arp_tpa));
	sendether(d, &out.arp, 46, bcea, ETHERTYPE_ARP);
	asked = getsecs();
	do {
		if (readether(d, &in.arp, sizeof(in.arp) + sizeof(in.pad), 1, &type) >= (ssize_t)sizeof(in.arp) &&
		    type == ETHERTYPE_ARP && in.arp.arp_op == htons(ARPOP_REPLY) &&
		    memcmp(in.arp.arp_spa, &d->destip, sizeof(in.arp.arp_spa)) == 0)
			return 1;
	} while (since(asked) < 1);
	return 0;
}

/* One line that is written over: "[#############-----------------]  45%  netroot.xz  4.8 of 10.7 MB". */
static void
bar(const char *name, uint32_t have, uint32_t all, unsigned quiet)
{
	char b[31];
	uint32_t i, n = all ? (uint32_t)((uint64_t)have * 30 / all) : 0;

	for (i = 0; i < 30; i++)
		b[i] = i < n ? '#' : '-';
	b[30] = '\0';
	printf("\r[%s] %3u%%  ", b, all ? (unsigned)((uint64_t)have * 100 / all) : 0);
	if (quiet)
		printf("waiting for the Mac app: %u s      ", quiet);
	else
		printf("%s  %u.%u of %u.%u MB      ", name, have / 1024, have % 1024 * 10 / 1024, all / 1024, all % 1024 * 10 / 1024);
}

/* `patience`: seconds of silence until it gives up, 0 for never. */
static int
fetch(struct iodesc **dp, const char *name, struct efifs_netfile *nf, unsigned patience)
{
	static struct {
		u_char header[UDP_TOTAL_HEADER_SIZE];
		uint32_t w[3];
		char data[BLOCK];
	} __packed __aligned(4) out, in;
	struct iodesc *d = *dp;
	uint32_t next = 0, burst = BURST, blocks = 1, size = 0, end, got, shown = 0;
	size_t len = strlen(name) + 1;
	satime_t asked, heard = getsecs(), started = heard;
	int there = 0;
	UINT8 *p = NULL;
	ssize_t n;

	memset(nf, 0, sizeof(*nf));
	strlcpy(nf->name, name, sizeof(nf->name));
	while (next < blocks) {
		/* Silent since `heard`. Bad news waits a little: a lost block is nothing to talk about. */
		if (since(heard) >= 3) {
			bar(name, next, p ? blocks : 0, since(heard));
			shown = 0;
			there = 0;
			if (patience && since(heard) >= patience)
				return ETIMEDOUT;
			if (since(started) >= RESTART) {
				if ((d = card_start()) == NULL) {
					delay(1000000);
					if ((d = card_start()) == NULL)
						return ENXIO;
				}
				*dp = d;
				started = getsecs();
			}
		}
		if (!there && !(there = is_there(d)))
			continue;
		end = next + burst;
		if (p != NULL && end > blocks)
			end = blocks;
		out.w[0] = htonl(0x4d525347);	/* MRSG */
		out.w[1] = htonl(next);
		out.w[2] = htonl(end - next);
		memcpy(out.data, name, len);
		sendudp(d, out.w, sizeof(out.w) + len);
		asked = getsecs();
		while (next < end && next < blocks) {
			/* Comes back early for anything that is not for us, which says nothing. */
			n = readudp(d, in.w, sizeof(in.w) + BLOCK, 1);
			if (n < (ssize_t)sizeof(in.w) || in.w[0] != htonl(0x4d525344)) {
				if (since(asked) < 1)
					continue;
				burst = burst > 1 ? burst / 2 : 1;	/* a slow card loses long bursts */
				break;
			}
			got = ntohl(in.w[1]);
			if (p != NULL && ntohl(in.w[2]) != size) {
				/* Another version of the app came back: its file from the start. */
				uefi_call_wrapper(BS->FreePages, 2, nf->data, nf->pages);
				p = NULL;
				next = 0;
				blocks = 1;
				break;
			}
			if (got > next && got + 1 == end) {
				burst = burst > 1 ? burst / 2 : 1;	/* the last one is here, `next` is lost */
				break;
			}
			if (got != next)
				continue;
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
			heard = started = getsecs();
			if (next == end && burst < BURST)
				burst++;
		}
		/* Every 2%: the firmware's console is slow. */
		if (p != NULL && next * 50ULL / blocks + 1 != shown) {
			shown = next * 50ULL / blocks + 1;
			bar(name, next, blocks, 0);
		}
	}
	nf->size = size;
	printf("\n");
	return 0;
}

/* Get the files, then let go of the network card: it must not write to memory any more. */
int
efinet_load(const char *kernel, const char *root)
{
	struct iodesc *d;
	int error;

	uefi_call_wrapper(ST->ConOut->ClearScreen, 1, ST->ConOut);
	printf("Starting from MacRemoteScreen on the network\n\n");
	if ((d = card_start()) == NULL) {
		printf("net: no network card\n");
		return ENXIO;
	}
	if ((error = fetch(&d, kernel, &efifs_net[0], 0)) == 0)
		error = fetch(&d, root, &efifs_net[1], 0);
	/* WiFi, ssh key and firmware, if the app has any for it. Starts without them as well. */
	if (error == 0 && fetch(&d, "mrs-setup", &efifs_setup, 120) != 0) {
		efifs_setup.data = 0;
		printf("\nStarting without settings from the Mac app\n");
	}
	if (sock >= 0)
		netif_close(sock);
	if (error)
		printf("\nnet: %s\n", error == ENOENT ? "the Mac app has no system for this Mac" :
		    error == ENOMEM ? "not enough memory" : "the network card stopped working");
	return error;
}

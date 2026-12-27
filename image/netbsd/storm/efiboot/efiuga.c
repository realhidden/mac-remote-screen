/*
 * efiuga: a framebuffer for the kernel on firmware that has no GOP, only the older
 * EFI 1.1 UGA Draw protocol (Apple's 2006-07 Macs: MacBook2,1, Macmini2,1, ...).
 *
 * Why: the stock loader passes a framebuffer only from GOP. Without one the kernel
 * gets no console on these Macs (the screen stays on the loader's last text) and mrsd
 * has nothing to draw on. UGA does not say where the framebuffer is, so it is found
 * the way GRUB's efi_uga does it: draw a marker down column 0 with UGA Blt, then look
 * for it at the start of each prefetchable memory BAR of every display-class PCI
 * device. The marker in row 1 gives the stride.
 */
#include <lib/libsa/stand.h>
#include <efi.h>
#include <efilib.h>
#include "efiboot.h"
#include "bootinfo.h"
#include "efiuga.h"

#define UGA_DRAW_PROTOCOL_GUID \
	{0x982c298b, 0xf4fa, 0x41cb, {0xb8, 0x38, 0x77, 0xaa, 0x68, 0x8f, 0xb8, 0x39}}
#define CONSOLE_CONTROL_PROTOCOL_GUID \
	{0xf42f7782, 0x12e, 0x4c12, {0x99, 0x56, 0x49, 0xf9, 0x43, 0x4, 0xf7, 0x21}}

typedef struct { UINT8 Blue, Green, Red, Reserved; } UGA_PIXEL;
enum { UgaVideoFill = 0 };
struct uga_draw;
typedef EFI_STATUS (EFIAPI *uga_get_mode)(struct uga_draw *, UINT32 *, UINT32 *,
    UINT32 *, UINT32 *);
typedef EFI_STATUS (EFIAPI *uga_blt)(struct uga_draw *, UGA_PIXEL *, UINTN,
    UINTN, UINTN, UINTN, UINTN, UINTN, UINTN, UINTN);
struct uga_draw {
	uga_get_mode GetMode;
	VOID *SetMode;
	uga_blt Blt;
};
struct console_control {
	VOID *GetMode;
	EFI_STATUS (EFIAPI *SetMode)(struct console_control *, UINTN);
	VOID *LockStdIn;
};

static EFI_GUID uga_guid = UGA_DRAW_PROTOCOL_GUID;
static EFI_GUID cc_guid = CONSOLE_CONTROL_PROTOCOL_GUID;

#define MARK		0x00121314u	/* B=0x14 G=0x13 R=0x12 */
#define MARK_MASK	0x00ffffffu
#define PROBE_STEP	0x10000u	/* bytes between candidate starts in a BAR */
#define PROBE_COUNT	32
#define STRIDE_MIN	640		/* pixels */
#define STRIDE_MAX	4096

static inline void
cfg_outl(uint16_t port, uint32_t v)
{
	__asm volatile("outl %0, %w1" :: "a"(v), "Nd"(port));
}

static inline uint32_t
cfg_inl(uint16_t port)
{
	uint32_t v;
	__asm volatile("inl %w1, %0" : "=a"(v) : "Nd"(port));
	return v;
}

static uint32_t
pci_read(u_int bus, u_int dev, u_int fn, u_int reg)
{
	cfg_outl(0xcf8, 0x80000000u | bus << 16 | dev << 11 | fn << 8 | (reg & 0xfc));
	return cfg_inl(0xcfc);
}

/* Look for the marker at the start of the BAR (in PROBE_STEP steps); fill base/stride. */
static int
probe_bar(uint32_t bar, uint32_t height, uint64_t *base, uint32_t *stride)
{
	u_int i, j;

	for (i = 0; i < PROBE_COUNT; i++) {
		volatile uint32_t *p = (volatile uint32_t *)(u_long)(bar + i * PROBE_STEP);
		if ((p[0] & MARK_MASK) != MARK)
			continue;
		if (height < 2)
			return 0;
		for (j = STRIDE_MIN; j <= STRIDE_MAX; j++) {
			if ((p[j] & MARK_MASK) == MARK) {
				*base = (u_long)p;
				*stride = j * 4;
				return 1;
			}
		}
		return 0;
	}
	return 0;
}

static int
find_framebuffer(uint32_t height, uint64_t *base, uint32_t *stride)
{
	u_int bus, dev, fn, nfn, b;
	uint32_t id, class, hdr, bar;

	for (bus = 0; bus < 256; bus++) {
		for (dev = 0; dev < 32; dev++) {
			id = pci_read(bus, dev, 0, 0x00);
			if ((id & 0xffff) == 0xffff)
				continue;
			hdr = pci_read(bus, dev, 0, 0x0c) >> 16 & 0xff;
			nfn = (hdr & 0x80) ? 8 : 1;
			for (fn = 0; fn < nfn; fn++) {
				if ((pci_read(bus, dev, fn, 0x00) & 0xffff) == 0xffff)
					continue;
				class = pci_read(bus, dev, fn, 0x08) >> 24;
				if (class != 0x03 ||
				    (pci_read(bus, dev, fn, 0x0c) >> 16 & 0x7f) != 0)
					continue;
				for (b = 0; b < 6; b++) {
					bar = pci_read(bus, dev, fn, 0x10 + b * 4);
					/* memory BAR (bit 0 clear), prefetchable (bit 3) */
					if ((bar & 1) || !(bar & 8))
						continue;
					/* 64-bit BAR: only use it below 4 GiB, skip the high half */
					if ((bar & 6) == 4) {
						if (pci_read(bus, dev, fn, 0x14 + b * 4) != 0) {
							b++;
							continue;
						}
					}
					if (probe_bar(bar & ~0xfu, height, base, stride))
						return 1;
					if ((bar & 6) == 4)
						b++;
				}
			}
		}
	}
	return 0;
}

int
efi_uga_framebuffer(struct btinfo_framebuffer *fb)
{
	struct uga_draw *uga;
	struct console_control *cc;
	UINT32 w, h, depth, refresh;
	UGA_PIXEL px;
	uint64_t base;
	uint32_t stride;

	if (EFI_ERROR(LibLocateProtocol(&uga_guid, (void **)&uga)) || uga == NULL) {
		printf("UGA: no GOP and no UGA: no framebuffer for the kernel\n");
		return -1;
	}
	if (EFI_ERROR(uefi_call_wrapper(uga->GetMode, 5, uga, &w, &h, &depth,
	    &refresh)) || w == 0 || h == 0) {
		printf("UGA: GetMode failed\n");
		return -1;
	}
	printf("UGA: %ux%u, no GOP; looking for the framebuffer\n", w, h);
	/* Apple: Blt draws only while the console is in graphics mode (back to text after). */
	if (EFI_ERROR(LibLocateProtocol(&cc_guid, (void **)&cc)))
		cc = NULL;
	if (cc != NULL)
		uefi_call_wrapper(cc->SetMode, 2, cc, 1);

	px.Blue = MARK & 0xff; px.Green = MARK >> 8 & 0xff;
	px.Red = MARK >> 16 & 0xff; px.Reserved = 0;
	uefi_call_wrapper(uga->Blt, 10, uga, &px, UgaVideoFill, 0, 0, 0, 0, 1, h, 0);
	if (!find_framebuffer(h, &base, &stride)) {
		if (cc != NULL)
			uefi_call_wrapper(cc->SetMode, 2, cc, 0);
		printf("UGA: framebuffer not found\n");
		return -1;
	}
	px.Blue = px.Green = px.Red = 0;
	uefi_call_wrapper(uga->Blt, 10, uga, &px, UgaVideoFill, 0, 0, 0, 0, 1, h, 0);
	if (cc != NULL)
		uefi_call_wrapper(cc->SetMode, 2, cc, 0);
	printf("UGA: framebuffer at 0x%lx, stride %u\n", (u_long)base, stride);

	memset(fb, 0, sizeof(*fb));
	fb->physaddr = base;
	fb->width = w;
	fb->height = h;
	fb->depth = 32;
	fb->stride = stride;
	fb->rnum = fb->gnum = fb->bnum = 8;
	fb->rpos = 16; fb->gpos = 8; fb->bpos = 0;
	return 0;
}

/*
 * GOP check (both loaders; the verbose one prints what it found): Apple GOPs of the
 * NVIDIA era can report a framebuffer base or stride that is not what the panel scans
 * out (Linux keeps a per-model table for that, sysfb_efi.c), and the kernel console
 * then comes out as slanted stripes. Draw the UGA probe's marker column through GOP Blt
 * and look for it in memory: at the GOP base (that gives the real stride), or else in
 * the display BARs. Use what was measured.
 */
#define GOP_STRIDE_MAX	8192	/* pixels */

#define VPRINTF(...) do { if (verbose) printf(__VA_ARGS__); } while (0)

void
efi_gop_verify(void *gopp, struct btinfo_framebuffer *fb, int verbose)
{
	EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = gopp;
	EFI_GRAPHICS_OUTPUT_BLT_PIXEL px;
	volatile uint32_t *p = (volatile uint32_t *)(u_long)fb->physaddr;
	uint32_t j, meas = 0, stride = 0, h = fb->height;
	uint64_t base = 0;
	int moved = 0;

	VPRINTF("MRS: GOP mode %u of %u: %ux%u, %u bpp, stride %u bytes, base 0x%lx\n",
	    (u_int)gop->Mode->Mode, (u_int)gop->Mode->MaxMode, fb->width, fb->height,
	    fb->depth, fb->stride, (u_long)fb->physaddr);
	if (fb->depth != 32 || h < 2)
		return;
	px.Blue = MARK & 0xff; px.Green = MARK >> 8 & 0xff;
	px.Red = MARK >> 16 & 0xff; px.Reserved = 0;
	uefi_call_wrapper(gop->Blt, 10, gop, &px, EfiBltVideoFill, 0, 0, 0, 0, 1, h, 0);
	/* The MacBook7,1's (NVIDIA) Blt is not in memory right after it returns: wait a bit. */
	for (j = 0; j < 200 && (p[0] & MARK_MASK) != MARK; j++)
		delay(1000);
	if ((p[0] & MARK_MASK) == MARK) {
		/* the marker is in column 0 only: the next hit is row 1 */
		for (j = 1; j <= GOP_STRIDE_MAX; j++) {
			if ((p[j] & MARK_MASK) == MARK) {
				meas = j * 4;
				break;
			}
		}
	} else if (find_framebuffer(h, &base, &stride)) {
		moved = 1;
	}
	px.Blue = px.Green = px.Red = 0;
	uefi_call_wrapper(gop->Blt, 10, gop, &px, EfiBltVideoFill, 0, 0, 0, 0, 1, h, 0);
	if (moved) {
		VPRINTF("MRS: marker not at the GOP base but at 0x%lx, stride %u: using that\n",
		    (u_long)base, stride);
		fb->physaddr = base;
		fb->stride = stride;
	} else if (meas == 0 && fb->physaddr == 0x80010000 && fb->stride == fb->width * 4 &&
	    fb->width <= 2048) {
		/*
		 * Apple's NVIDIA-era GOPs (MacBook5,1/6,1/7,1 and kin, Linux sysfb_efi.c) scan
		 * out 2048 pixels per row at 0x80010000 but report width * 4. Seen on the
		 * MacBook7,1: the loader's marks came out as five slanted groups.
		 */
		VPRINTF("MRS: marker not found (pixel 0 reads 0x%x); Apple NVIDIA GOP: stride 8192\n",
		    p[0]);
		fb->stride = 2048 * 4;
	} else if (meas == 0) {
		VPRINTF("MRS: marker not found (pixel 0 reads 0x%x): keeping the GOP values\n", p[0]);
	} else if (meas != fb->stride) {
		VPRINTF("MRS: measured stride %u bytes, GOP said %u: using the measured one\n",
		    meas, fb->stride);
		fb->stride = meas;
	} else {
		VPRINTF("MRS: GOP base and stride verified\n");
	}
}
#undef VPRINTF

/*
 * Verbose-boot marks for a Mac that resets with nothing on the screen: after
 * ExitBootServices there is no console, so exec paints numbered blocks along the top
 * of the framebuffer the kernel is about to get, and holds each on the TSC.
 */
extern struct btinfo_framebuffer btinfo_framebuffer;

void
efi_fb_mark(int slot, uint32_t rgb)
{
	struct btinfo_framebuffer *fb = &btinfo_framebuffer;
	u_int x, y;

	if (fb->physaddr == 0 || fb->depth != 32)
		return;
	for (y = 0; y < 24 && y < fb->height; y++) {
		volatile uint32_t *row =
		    (volatile uint32_t *)(u_long)(fb->physaddr + y * fb->stride);
		for (x = slot * 80; x < slot * 80 + 72 && x < fb->width; x++)
			row[x] = rgb;
	}
}

/* Busy-wait that works after ExitBootServices (no BS->Stall); assumes a ~2 GHz TSC. */
void
efi_spin(u_int ms)
{
	uint32_t lo, hi;
	uint64_t t0, now;

	__asm volatile("rdtsc" : "=a"(lo), "=d"(hi));
	t0 = (uint64_t)hi << 32 | lo;
	do {
		__asm volatile("rdtsc" : "=a"(lo), "=d"(hi));
		now = (uint64_t)hi << 32 | lo;
	} while (now - t0 < (uint64_t)ms * 2000000);
}

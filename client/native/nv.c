/*
 * GeForce2 MX (NV11) in the iMac G4. NetBSD's gffb(4) leaves it at Open Firmware's 256 colours; this
 * sets 32 bits, and the video overlay under it, which converts UYVY, scales, and swaps buffers at
 * the refresh. Registers as in xf86-video-nv. Only for the flat panel on head 1.
 */
#include <sys/types.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <dev/pci/pciio.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>
#include "ppc.h"

#define DRV	0x2000		/* gffb's mmap starts here in video memory */
#define OV(i)	((8 << 20) + (i) * 0x3a0000)	/* above the console's glyph cache; Picture::fits_overlay */
#define UI	(19 << 20)
#define MAPPED	(24 << 20)
#define KEY	0x00010001	/* the pixel the video shows through: OVERLAY_KEY in client/src/main.rs */

static volatile uint8_t *R;
static int stride8, W, H;
uint8_t *mrs_nv_overlay[3];

static uint32_t rd(uint32_t a)
{
	uint32_t v;

	__asm volatile("lwbrx %0,0,%1; eieio" : "=r"(v) : "r"(R + a) : "memory");
	return v;
}
static void wr(uint32_t a, uint32_t v)
{
	__asm volatile("stwbrx %0,0,%1; eieio" :: "r"(v), "r"(R + a) : "memory");
}
static void wb(uint32_t a, uint8_t v) { R[a] = v; __asm volatile("eieio" ::: "memory"); }
static uint8_t rb(uint32_t a) { uint8_t v = R[a]; __asm volatile("eieio" ::: "memory"); return v; }
static uint8_t cr(int i) { wb(0x6033d4, i); return rb(0x6033d5); }
static void crw(int i, uint8_t v) { wb(0x6033d4, i); wb(0x6033d5, v); }

static void depth(int code, int stride, int little, uint32_t start)
{
	crw(0x1f, 0x57);	/* unlock */
	crw(0x46, (cr(0x46) & 0x7f) | (little ? 0 : 0x80));
	crw(0x13, stride / 8);
	crw(0x19, (cr(0x19) & 0x1f) | (stride / 8 & 0x700) >> 3);
	crw(0x28, (cr(0x28) & ~7) | code);
	wr(0x602800, start);
}

/* The 32-bit page (w * 4 bytes a row, B G R X), or NULL when this is not the card, with nothing changed. */
uint8_t *mrs_nv_open(int fd, int w, int h, int stride)
{
	uint32_t bar = 0;
	uint8_t *v;

	for (int u = 0; u < 4 && bar == 0; u++) {
		char path[16];
		int p;

		snprintf(path, sizeof(path), "/dev/pci%d", u);
		if ((p = open(path, O_RDWR)) < 0)
			continue;
		for (int dev = 0; dev < 32 && bar == 0; dev++) {
			struct pciio_bdf_cfgreg c = { .bus = 0, .device = dev, .function = 0, .cfgreg = { .reg = 0 } };

			if (ioctl(p, PCI_IOC_BDF_CFGREAD, &c) < 0 || (c.cfgreg.val & 0xfff0ffff) != 0x011010de)
				continue;
			c.cfgreg.reg = 0x10;
			if (ioctl(p, PCI_IOC_BDF_CFGREAD, &c) == 0)
				bar = c.cfgreg.val & ~15U;
		}
		close(p);
	}
	if (bar == 0 || w % 8 != 0 || w * h > 1280 * 1024)
		return NULL;
	R = mmap(NULL, 0x1000000, PROT_READ | PROT_WRITE, MAP_SHARED, fd, bar);
	if (R == MAP_FAILED)
		return R = NULL;
	v = mmap(NULL, MAPPED, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
	/* 32 MB of memory; 8 or (left by a client that was killed) 32 bits on the panel's head. */
	if (v == MAP_FAILED || rd(0x10020c) < 32 << 20 || !(cr(0x28) & 0x80) || ((cr(0x28) & 7) != 1 && (cr(0x28) & 7) != 3)) {
		munmap((void *)R, 0x1000000);
		if (v != MAP_FAILED)
			munmap(v, MAPPED);
		return R = NULL;
	}
	stride8 = stride;
	W = w;
	H = h;
	for (int i = 0; i < 3; i++)
		mrs_nv_overlay[i] = v + OV(i) - DRV;
	v += UI - DRV;
	for (int i = 0; i < w * h; i++)
		((volatile uint32_t *)v)[i] = 0;
	depth(3, w * 4, 1, UI);
	wb(0x6833c8, 0);
	for (int i = 0; i < 256 * 3; i++)
		wb(0x6833c9, i / 3);
	wr(0x600860, rd(0x600860) & ~0x1000);	/* the overlay belongs to head 1 */
	wr(0x602860, rd(0x602860) | 0x1000);
	for (int b = 0; b < 8; b += 4) {
		wr(0x8900 + b, 0);
		wr(0x8908 + b, (32 << 20) - 1);
		wr(0x8910 + b, 0x1000);
		wr(0x8918 + b, 0x1000);
	}
	wr(0x8b00, KEY);
	return v;
}

void mrs_nv_hide(void)
{
	wr(0x8704, 1);
	wr(0x8700, 0);
}

/* Back to gffb's 8 bits. Stores only: also called from a signal handler. */
void mrs_nv_off(void)
{
	if (R == NULL)
		return;
	mrs_nv_hide();
	depth(1, stride8, 0, DRV);
}

/* Slot b is on the panel until the refresh that shows the other one. */
int mrs_nv_busy(int b)
{
	return (rd(0x8700) & 1U << b * 4) != 0;
}

/* Buffer i, w * h, in slot b (0 or 1): fills the panel from the next refresh on. */
void mrs_nv_show(int b, int i, int w, int h)
{
	int o = b * 4;

	__asm volatile("sync" ::: "memory");
	wr(0x8920 + o, OV(i));
	wr(0x8928 + o, h << 16 | w);
	wr(0x8930 + o, 0);
	wr(0x8938 + o, (w << 20) / W);
	wr(0x8940 + o, (h << 20) / H);
	wr(0x8948 + o, 0);
	wr(0x8950 + o, H << 16 | W);
	wr(0x8958 + o, ((w + 15) & ~15) * 2 | 1 << 20);
	wr(0x8704, 0);
	wr(0x8700, 1U << o);
}

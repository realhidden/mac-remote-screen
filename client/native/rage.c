/*
 * ATI Rage Pro in the iMac G3: its video overlay takes the decoder's planes as they are, a third of what RGB costs
 * over PCI. Registers as in xf86-video-mach64. The drawing engine is left alone: it hangs there.
 */
#include <sys/types.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/sysctl.h>
#include <dev/pci/pciio.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <unistd.h>
#include "ppc.h"

#define KEY	0x00010001	/* the pixel the video shows through: OVERLAY_KEY in client/src/main.rs */
#define B0(n)	(0x400 + (n) * 4)
#define B1(n)	(((n) - 0x100) * 4)

static volatile uint8_t *R;
static uint32_t at[3], crtc[2];	/* crtc: how the firmware left the screen, if we changed it */
static int wide;
static int W, H, luma;	/* of a buffer: whole macroblocks, as wide as the overlay gets */
uint8_t *mrs_rage_overlay[3];

static uint32_t rd(int a)
{
	uint32_t v;

	__asm volatile("lwbrx %0,0,%1; eieio" : "=r"(v) : "r"(R + a) : "memory");
	return v;
}
static void wr(int a, uint32_t v)
{
	__asm volatile("stwbrx %0,0,%1; eieio" :: "r"(v), "r"(R + a) : "memory");
}

static uint32_t cfg(int p, int dev, int reg)
{
	struct pciio_bdf_cfgreg c = { .bus = 0, .device = dev, .function = 0, .cfgreg = { .reg = reg } };

	return ioctl(p, PCI_IOC_BDF_CFGREAD, &c) < 0 ? ~0U : c.cfgreg.val;
}

static int rage_pro(uint32_t id)
{
	switch (id) {
	case 0x47421002: case 0x47441002: case 0x47491002: case 0x47501002: case 0x47511002:
		return 1;
	}
	return 0;
}

/* A register of the clock chip; v < 0 only reads it. */
static int pll(int i, int v)
{
	uint32_t c = rd(B0(0x24)) & ~0x00fffe00U;	/* CLOCK_CNTL */

	c |= i << 10;
	if (v >= 0) {
		wr(B0(0x24), c | 0x200);
		wr(B0(0x24), c | 0x200 | v << 16 | 0x40);
	}
	wr(B0(0x24), c);
	return rd(B0(0x24)) >> 16 & 0xff;
}

/*
 * The iMac G3's own 800x600 at 95 Hz, but 768 pixels in the time of 800: a slower clock and as much shorter lines, 60 kHz
 * as before. Its tube shows that 16 pixels too far left (seen on one). The memory's timing for the screen counts in
 * pixels, so it changes too.
 */
#define OWN_LINE	0x00630081U
#define OWN_SYNC	0x000a0267U
#define OWN_CLOCK	216
#define WIDE_LINE	0x005f007cU
#define WIDE_SYNC	0x000a0261U
#define WIDE_CLOCK	208
static void clock_to(int new, int old)
{
	uint32_t d = rd(B0(8)), o = rd(B0(9));		/* DSP_CONFIG, DSP_ON_OFF */

	pll(7, new);
	wr(B0(8), (d & ~0x3fffU) | ((d & 0x3fff) * old + new / 2) / new);
	wr(B0(9), (o & ~0x7ffU) | ((o & 0x7ff) * old + new / 2) / new);
}

/*
 * The screen as wide as the overlay: a CRT shows any width sharply. The lines take as long as before and their sync is
 * the same, so nothing changes for the tube; what is left out is black, half of it on each side.
 */
static int narrow(int w)
{
	uint32_t d = rd(B0(0)), s = rd(B0(1));	/* CRTC_H_TOTAL_DISP, CRTC_H_SYNC_STRT_WID; in units of 8 pixels */
	uint32_t want = MRS_RAGE_MBS * 2, less = w / 8 - want, have = (d >> 16 & 0xff) + 1, sync = (s >> 4 & 0x100) | (s & 0xff);
	const char *e = getenv("MRS_NARROW");

	if (w <= MRS_RAGE_MBS * 16 || w % 16 != 0 || (e != NULL && *e == '0') || (rd(B0(0x07)) & 0x00400000) /* locked */)
		return w;
	if (d == WIDE_LINE && s == WIDE_SYNC && pll(7, -1) == WIDE_CLOCK) {	/* the same, but wide */
		crtc[0] = OWN_LINE;
		crtc[1] = OWN_SYNC;
		wide = 1;
		return MRS_RAGE_MBS * 16;
	}
	if (have == want) {	/* a client that was killed left it so */
		d += less << 16;
		sync += less / 2;
	} else if (have != (uint32_t)w / 8 || sync <= want)
		return w;
	crtc[0] = d;
	crtc[1] = (s & ~0x10ffU) | (sync & 0x100) << 4 | (sync & 0xff);
	if (crtc[0] == OWN_LINE && crtc[1] == OWN_SYNC && (rd(B0(0x24)) & 3) == 0 && pll(7, -1) == OWN_CLOCK) {
		clock_to(WIDE_CLOCK, OWN_CLOCK);
		wr(B0(1), WIDE_SYNC);
		wr(B0(0), WIDE_LINE);
		wide = 1;
		return MRS_RAGE_MBS * 16;
	}
	sync -= less / 2;
	wr(B0(1), (s & ~0x10ffU) | (sync & 0x100) << 4 | (sync & 0xff));
	wr(B0(0), d - (less << 16));
	return MRS_RAGE_MBS * 16;
}

/* As it was. Registers only: also called from a signal handler. */
void mrs_rage_close(void)
{
	mrs_rage_hide();
	if (R != NULL && crtc[0] != 0) {
		if (wide) {
			wide = 0;
			clock_to(OWN_CLOCK, WIDE_CLOCK);
		}
		wr(B0(1), crtc[1]);
		wr(B0(0), crtc[0]);
	}
}

/*
 * The card fetches a picture from RAM by itself while the CPU works on the next one, as X.org's DMA for textures does.
 * That costs the decoder a third of what copying does. A list tells it where the pieces lie: physical addresses, which
 * our kernel gives for locked memory (hw.mach64_phys).
 */
#define PAGE	4096U
#define DONE	0x02000000U	/* in CRTC_INT_CNTL; written, it is cleared */
#define ENTRIES	(PAGE / 16)
static struct wired { uint8_t *v; size_t n; uint32_t *p; } wired[24];
static pthread_mutex_t wired_lock = PTHREAD_MUTEX_INITIALIZER;
static uint32_t *list, list_at;
int mrs_rage_fetches;

static int wire(struct wired *w, size_t n)
{
	n = (n + PAGE - 1) & ~(size_t)(PAGE - 1);
	w->v = mmap(NULL, n, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
	w->n = n;
	if (w->v == MAP_FAILED)
		return 0;
	if ((w->p = malloc(n / PAGE * 4)) != NULL && mlock(w->v, n) == 0) {
		size_t i;

		for (i = 0; i < n / PAGE; i++) {
			uint32_t v = (uint32_t)(uintptr_t)w->v + i * PAGE;
			size_t size = 4;

			if (sysctlbyname("hw.mach64_phys", &w->p[i], &size, &v, sizeof(v)) != 0)
				break;
		}
		if (i == n / PAGE)
			return 1;
	}
	free(w->p);
	munmap(w->v, n);
	return 0;
}

void *mrs_rage_alloc(size_t n)
{
	void *v = NULL;

	if (!mrs_rage_fetches)
		return NULL;
	pthread_mutex_lock(&wired_lock);
	for (int i = 0; i < 24; i++)
		if (wired[i].v == NULL) {
			if (wire(&wired[i], n))
				v = wired[i].v;
			else
				wired[i].v = NULL;
			break;
		}
	pthread_mutex_unlock(&wired_lock);
	return v;
}

void mrs_rage_free(void *unused, uint8_t *v)
{
	pthread_mutex_lock(&wired_lock);
	for (int i = 0; i < 24; i++)
		if (wired[i].v == v) {
			munmap(v, wired[i].n);
			free(wired[i].p);
			wired[i].v = NULL;
		}
	pthread_mutex_unlock(&wired_lock);
}

/* n bytes from `from` on, to `to` in video memory. How many entries there are then. */
static int entries(int k, const struct wired *w, uint32_t from, uint32_t to, uint32_t n)
{
	while (n > 0 && k < (int)ENTRIES) {
		uint32_t m = PAGE - from % PAGE;

		m = m < n ? m : n;
		list[k * 4] = __builtin_bswap32(to);
		list[k * 4 + 1] = __builtin_bswap32(w->p[from / PAGE] + from % PAGE);
		list[k * 4 + 2] = __builtin_bswap32(m);
		list[k * 4 + 3] = 0;
		k++;
		from += m;
		to += m;
		n -= m;
	}
	return k;
}

/*
 * The rows of macroblocks with a 1 in `row` into buffer i, and sleep until they are there. 0: nothing done, the CPU has to.
 */
int mrs_rage_fetch(int i, const struct mrs_pic *p, const uint8_t *row, int rows)
{
	struct wired w = { 0 };
	uint32_t from, bytes = 0;
	int k = 0;

	if (!mrs_rage_fetches || p->sy != W || p->sc != W / 2 || rows != H / 16 || p->cb != p->y + luma || p->cr != p->cb + luma / 4)
		return 0;
	pthread_mutex_lock(&wired_lock);
	for (int j = 0; j < 24; j++)
		if (wired[j].v != NULL && p->y >= wired[j].v && p->y + luma / 2 * 3 <= wired[j].v + wired[j].n)
			w = wired[j];
	pthread_mutex_unlock(&wired_lock);
	if (w.v == NULL || (rd(0x418) & DONE) == 0)
		return 0;
	from = p->y - w.v;
	for (int pl = 0; pl < 3; pl++) {
		uint32_t line = pl ? W * 4 : W * 16, off = pl == 0 ? 0 : pl == 1 ? luma : luma / 4 * 5;

		for (int y = 0, e; y < rows; y = e + 1) {
			for (e = y; e < rows && row[e]; e++)
				;
			if (e == y)
				continue;
			k = entries(k, &w, from + off + y * line, at[i] + off + y * line, (e - y) * line);
			bytes += (e - y) * line;
		}
	}
	if (k == (int)ENTRIES)
		return 0; /* perhaps not all of it */
	if (k == 0)
		return 1;
	list[k * 4 - 2] |= __builtin_bswap32(0x80000000);
	__asm volatile("sync" ::: "memory");
	wr(0x418, (rd(0x418) & 0x2555528a) | DONE); /* the marks of others stay */
	wr(0x1bc, list_at);
	/* 48 KB take a millisecond. */
	for (int n = 0, us = bytes / 48 + 200; n < 100; n++, us = 1000) {
		struct timespec t = { 0, us * 1000 };

		nanosleep(&t, NULL);
		if (rd(0x418) & DONE)
			return 1;
	}
	fprintf(stderr, "[rage] the card does not fetch: the CPU copies\n");
	mrs_rage_fetches = 0;
	return 0;
}

static void fetching(int p, int dev)
{
	struct pciio_bdf_cfgreg c = { .bus = 0, .device = dev, .function = 0, .cfgreg = { .reg = 4 } };
	static struct wired l;
	const char *e = getenv("MRS_FETCH");

	if (W % 128 != 0 || (e != NULL && *e == '0') || !wire(&l, PAGE))
		return;
	c.cfgreg.val = (cfg(p, dev, 4) & 0xffff) | 4;	/* it may use the bus; the status bits stay */
	if (ioctl(p, PCI_IOC_BDF_CFGWRITE, &c) < 0)
		return;
	list = (uint32_t *)l.v;
	list_at = l.p[0];
	wr(B0(0x28), (rd(B0(0x28)) | 0x08000000) & ~0x40U);
	/* One piece to see that it works: of the list itself, to where nothing is shown yet. */
	mrs_rage_fetches = 1;
	entries(0, &l, 0, at[0], 64);
	list[2] |= __builtin_bswap32(0x80000000);
	__asm volatile("sync" ::: "memory");
	wr(0x418, (rd(0x418) & 0x2555528a) | DONE);
	wr(0x1bc, list_at);
	usleep(2000);
	if ((rd(0x418) & DONE) == 0)
		mrs_rage_fetches = 0;
}

/*
 * Buffers for pictures of w * h above the `used` bytes of the framebuffer. The width of the screen from now on.
 * 0: not this card, or no room; nothing changed.
 */
int mrs_rage_open(int w, int h, int used)
{
	uint32_t n, vram, first = (used + 0xffff) & ~0xffff;
	uint8_t *v = MAP_FAILED, *f;
	off_t cached = 0;	/* our kernel (image/netbsd/storm/kernel/build.sh) maps video memory cacheable there */
	int on;
	size_t size = sizeof(on);
	const char *e = getenv("MRS_BURST");

	W = MRS_RAGE_PITCH((w + 15) & ~15);
	if (W % 64 == 0 && w % 16 == 0 && (e == NULL || *e != '0') && sysctlbyname("hw.mach64_burst", &on, &size, NULL, 0) == 0 && on)
		cached = (off_t)1 << 32;
	H = (h + 15) & ~15;
	luma = W * H;
	n = luma / 2 * 3;
	for (int u = 0; u < 4 && R == NULL; u++) {
		char path[16];
		int p;

		snprintf(path, sizeof(path), "/dev/pci%d", u);
		if ((p = open(path, O_RDWR)) < 0)
			continue;
		for (int dev = 0; dev < 32 && R == NULL; dev++) {
			if (!rage_pro(cfg(p, dev, 0)))
				continue;
			R = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED, p, cfg(p, dev, 0x18) & ~15U);
			if (R == MAP_FAILED) {
				R = NULL;
				break;
			}
			vram = rd(B0(0x2c)) & 15;	/* MEM_CNTL */
			vram = vram < 8 ? (vram + 1) << 19 : vram < 12 ? (vram - 3) << 20 : (vram - 7) << 21;
			/* 32 bits on the screen, and the registers we think they are. */
			if ((rd(B0(0x38)) & 0xffff) == cfg(p, dev, 0) >> 16 && (rd(B0(0x07)) >> 8 & 7) == 6 && first + 3 * n <= vram)
				v = mmap(NULL, 3 * n, PROT_READ | PROT_WRITE, MAP_SHARED, p, cached + (cfg(p, dev, 0x10) & ~15U) + first);
			if (v == MAP_FAILED) {
				munmap((void *)R, 4096);
				R = NULL;
				break;
			}
			if (cached == 0)
				continue;
			mrs_g3_burst = 1;
			at[0] = first;
			fetching(p, dev);
			/* The framebuffer too: the upper half of the aperture, which swaps the bytes of a pixel. */
			f = mmap(NULL, used, PROT_READ | PROT_WRITE, MAP_SHARED, p, cached + (cfg(p, dev, 0x10) & ~15U) + 0x800000);
			if (f != MAP_FAILED && w % 32 == 0) {
				mrs_g3_fb = f;
				mrs_g3_fb_end = f + used;
			}
		}
		close(p);
	}
	if (R == NULL)
		return 0;
	for (int i = 0; i < 3; i++) {
		at[i] = first + i * n;
		mrs_rage_overlay[i] = v + i * n;
	}
	wr(B0(0x28), rd(B0(0x28)) | 0x08000000);	/* BUS_CNTL: the registers below */
	wr(B1(0x109), 0x80000000);	/* off, but the registers work */
	wr(B1(0x102), 0);		/* no key in the video, */
	wr(B1(0x103), 0);
	wr(B1(0x104), KEY);		/* one in the graphics */
	wr(B1(0x105), 0xffffff);
	wr(B1(0x106), 5 << 4);
	wr(B1(0x10b), 0);
	wr(B1(0x114), 0);		/* one buffer; no capture */
	wr(B1(0x116), 0);
	wr(B1(0x117), 0);
	wr(B1(0x154), 16 << 16 | 16 << 8 | 0);	/* saturation, brightness */
	wr(B1(0x155), 0x00002000);	/* the filter: X.org's */
	wr(B1(0x156), 0x0d06200d);
	wr(B1(0x157), 0x0d0a1c0d);
	wr(B1(0x158), 0x0c0e1a0c);
	wr(B1(0x159), 0x0c14140c);
	return narrow(w);
}

/* Stores only: also called from a signal handler. */
void mrs_rage_hide(void)
{
	if (R != NULL)
		wr(B1(0x109), 0x80000000);
}

/* Buffer i on the screen, its left `w` columns and `h` rows. `on`: the last one was shown the same way. */
void mrs_rage_show(int i, int w, int h, int on)
{
	__asm volatile("sync" ::: "memory");
	wr(B1(0x10d), at[i]);
	wr(B1(0x175), at[i] + luma);
	wr(B1(0x176), at[i] + luma / 4 * 5);
	if (on)
		return;
	wr(B1(0x10f), W);
	wr(B1(0x100), 0x80000000);			/* from 0, 0 */
	wr(B1(0x101), (w - 1) << 16 | (h - 1));
	wr(B1(0x108), 1 << 28 | 1 << 12);		/* 1:1; its clock is the pixels' */
	wr(B1(0x10a), w << 16 | h);
	wr(B1(0x112), 0x000a000b);			/* planes, 4:2:0 */
	wr(B1(0x109), 0xc0000001);
}

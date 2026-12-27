/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * FaceTime HD camera (Broadcom 1570, PCIe) of the 2013-2017 MacBooks, for NetBSD's video(4).
 *
 * The chip's start-up sequence, its firmware protocol and the command numbers come from the Linux
 * driver facetimehd (https://github.com/patjak/facetimehd), which reverse-engineered them:
 *   Copyright (C) 2014 Patrik Jakobsson <patrik.r.jakobsson@gmail.com>
 *   Copyright (C) 2015 Sven Schnelle <svens@stackframe.org>
 * This is a derived work under the same licence, GPL version 2 only.
 *
 * The chip has a DRAM controller ("S2") with 128 MB of its own memory and an image processor
 * ("ISP") that runs Apple's firmware out of it. The host talks to the firmware through rings of
 * messages in that memory; pictures are written into host memory through a small page table.
 *
 * Unlike the Linux driver this one leaves the chip alone until /dev/video is opened, and shuts it
 * down at the last close: a camera that does not start cannot hold up the boot or a suspend.
 */

#include <sys/cdefs.h>
#include <sys/param.h>
#include <sys/systm.h>
#include <sys/atomic.h>
#include <sys/bus.h>
#include <sys/condvar.h>
#include <sys/device.h>
#include <sys/endian.h>
#include <sys/intr.h>
#include <sys/kernel.h>
#include <sys/kmem.h>
#include <sys/kthread.h>
#include <sys/module.h>
#include <sys/mutex.h>
#include <sys/proc.h>
#include <sys/queue.h>

#include <dev/firmload.h>
#include <dev/pci/pcireg.h>
#include <dev/pci/pcivar.h>
#include <dev/pci/ppbvar.h>
#include <dev/video_if.h>

#include <dev/acpi/acpivar.h>
#include <dev/acpi/acpi_pci.h>

#define FTHD_FPS		15		/* what mrsd sends */
#define FTHD_MEM_MAX		0x8000000	/* 128 MB */
#define FTHD_FW_SIZE		0x800000	/* the firmware's share, at 0 */
#define FTHD_NBUF		4
#define FTHD_NSLOT		0x1000		/* pages the chip can map */
#define FTHD_BUF_SLOTS		512		/* of them, for each buffer */
#define FTHD_MIN_W		320
#define FTHD_MIN_H		240
#define FTHD_MAX_W		1280
#define FTHD_MAX_H		720
#define FTHD_NCHAN		32

/* PCI configuration space: the core's own interrupt status and mask */
#define FTHD_CONF_INTSTS	0x90
#define FTHD_CONF_INTMASK	0x94
#define  FTHD_CONF_INT		0x200

/* S2 registers with a name; the others are written once, in fthd_ddr_init() */
#define S2_REFCLK		0x0004
#define  S2_REFCLK_25MHZ	__BIT(3)
#define S2_PLL_STATUS		0x000c
#define  S2_PLL_LOCKED		__BIT(15)
#define S2_DDR_STATUS		0x2018
#define  S2_DDR_BUSY		__BIT(0)
#define S2_VDL_CTL		0x2848
#define S2_VDL_STATUS		0x284c
#define S2_IOMMU(slot)		(0x9000 + (slot) * 4)

/* ISP registers */
#define ISP_CPU_RUN		0x40004
#define ISP_CPU_CTL		0x40008
#define ISP_IRQ_STATUS		0x41000
#define  ISP_IRQ_CHANNELS	0xf0
#define ISP_IRQ_ENABLE		0x41004
#define ISP_DOORBELL		0x41020
#define ISP_IRQ_CLEAR		0x41024
#define ISP_FW_CHAN		0xc3000
#define ISP_FW_QUEUE		0xc3004
#define ISP_FW_SIZE		0xc3008
#define ISP_FW_HEAP_SIZE	0xc300c
#define ISP_FW_HEAP_ADDR	0xc3010
#define ISP_FW_HEAP_SIZE2	0xc3014
#define ISP_FW_C3018		0xc3018
#define ISP_FW_ARGS		0xc301c
#define  ISP_FW_MAGIC		0x8042006

/* firmware commands */
#define CMD_START		0x0000
#define CMD_STOP		0x0001
#define CMD_CONFIG_GET		0x0003
#define CMD_PRINT_ENABLE	0x0004
#define CMD_POWER_DOWN		0x000a
#define CMD_CH_START		0x0100
#define CMD_CH_STOP		0x0101
#define CMD_CH_BUFFER_RETURN	0x0104
#define CMD_CH_CAMERA_CONFIG	0x0106
#define CMD_CH_CAMERA_SELECT	0x0107
#define CMD_CH_INFO_GET		0x010d
#define CMD_CH_RECYCLE_MODE	0x010e
#define CMD_CH_RECYCLE_START	0x010f
#define CMD_CH_SET_FILE_LOAD	0x0111
#define CMD_CH_SIF_FORMAT	0x0115
#define CMD_CH_ERR_HANDLE	0x0124
#define CMD_CH_AE_FPS_MAX	0x0208
#define CMD_CH_AE_FPS_MIN	0x020a
#define CMD_CH_AE_SPEED		0x0218
#define CMD_CH_AE_STABILITY	0x021a
#define CMD_CH_AE_TO_STABLE	0x0229
#define CMD_CH_AWB_START	0x0300
#define CMD_CH_CROP_SET		0x0801
#define CMD_CH_OUTPUT_SET	0x0b01
#define CMD_CH_BRIGHTNESS	0x0b02
#define CMD_CH_CONTRAST		0x0b03
#define CMD_CH_SATURATION	0x0b04
#define CMD_CH_HUE		0x0b05
#define CMD_CH_DRC_START	0x0c00
#define CMD_CH_FACE_START	0x0d00
#define CMD_CH_FACE_STOP	0x0d01
#define CMD_CH_FACE_DISABLE	0x0d04
#define CMD_CH_FACE_ENABLE	0x0d05
#define CMD_CH_STREAMING_MODE	0x8106
#define CMD_CH_AE_METERING	0x8206
#define CMD_CH_TEMPORAL_START	0xc100
#define CMD_CH_TEMPORAL_STOP	0xc101
#define CMD_CH_MOTION_START	0xc102
#define CMD_CH_MOTION_STOP	0xc103
#define CMD_CH_TEMPORAL_ENABLE	0xc113
#define CMD_CH_TEMPORAL_DISABLE	0xc114
#define CMD_CH_TONE_START	0xc300

/* Entries of a ring: 64 bytes, three words used. Bit 0 of the address says whose turn it is. */
#define RING_ENTRY		64
#define RING_ADDR		0
#define RING_REQUEST		4
#define RING_RESPONSE		8

struct fthd_chan {
	uint32_t	type;		/* 0: from us, 1 and 2: from the firmware */
	uint32_t	source;		/* its interrupt and doorbell bit */
	uint32_t	size;
	uint32_t	offset;
	uint32_t	idx;
};

/* A piece of the chip's memory. */
struct fthd_mem {
	TAILQ_ENTRY(fthd_mem) link;	/* by offset */
	uint32_t	offset;
	uint32_t	size;
};

struct fthd_dma_desc {
	uint32_t	addr[3];
	uint32_t	unknown[3];
	uint32_t	count;
	uint32_t	pool;
	uint32_t	tag[2];		/* ours, comes back with the picture */
} __packed;

struct fthd_dma_list {
	uint32_t	field0;
	uint32_t	count;
	struct fthd_dma_desc desc[4];
	uint8_t		unknown[216];
} __packed;
CTASSERT(sizeof(struct fthd_dma_list) == 0x180);

enum fthd_buf_state { BUF_IDLE, BUF_QUEUED, BUF_COPY };

struct fthd_buf {
	uint8_t		*data;
	size_t		size;
	bus_dmamap_t	map;
	bool		loaded;
	uint32_t	desc;		/* chip memory of its fthd_dma_list */
	enum fthd_buf_state state;
};

struct fthd_softc {
	device_t	sc_dev;
	device_t	sc_video;
	pci_chipset_tag_t sc_pc;
	pcitag_t	sc_tag;
	u_int		sc_bus, sc_devno, sc_func;
	bus_dma_tag_t	sc_dmat;
	pci_intr_handle_t *sc_pihp;
	void		*sc_ih;

	bus_space_tag_t	sc_s2t, sc_memt, sc_ispt;
	bus_space_handle_t sc_s2h, sc_memh, sc_isph;
	bus_size_t	sc_s2s, sc_mems, sc_isps;

	kmutex_t	sc_lock;	/* open, close, start, stop, sleep */
	bool		sc_running;	/* the firmware takes commands */
	bool		sc_dead;	/* it stopped answering */
	uint32_t	sc_width, sc_height;
	uint32_t	sc_sensor_w, sc_sensor_h;
	uint32_t	sc_nsensor;

	kmutex_t	sc_ring_lock;	/* rings, chip memory, buffer states, sc_streaming */
	kcondvar_t	sc_ring_cv;
	TAILQ_HEAD(, fthd_mem) sc_memlist;
	struct fthd_chan sc_chan[FTHD_NCHAN];
	uint32_t	sc_nchan;
	struct fthd_chan *sc_terminal, *sc_io, *sc_debug, *sc_h2t, *sc_t2h, *sc_malloc, *sc_io_t2h;
	struct fthd_buf	sc_buf[FTHD_NBUF];
	bool		sc_streaming;
	int		sc_frameno;

	kmutex_t	sc_intr_lock;
	kcondvar_t	sc_intr_cv;
	bool		sc_intr_pending;
	bool		sc_thread_exit;
	lwp_t		*sc_thread;

	void		*sc_scratch;	/* where unused slots point */
	bus_dmamap_t	sc_scratch_map;
	bool		sc_scratch_loaded;
};

static int	fthd_match(device_t, cfdata_t, void *);
static void	fthd_attach(device_t, device_t, void *);
static int	fthd_detach(device_t, int);

CFATTACH_DECL_NEW(fthd, sizeof(struct fthd_softc), fthd_match, fthd_attach, fthd_detach, NULL);

/* ---- access ---------------------------------------------------------------------------------- */

/* The bus wants a configuration write behind every register write; the ID register ignores it. */
static void
fthd_post(struct fthd_softc *sc)
{
	pci_conf_write(sc->sc_pc, sc->sc_tag, PCI_ID_REG, 0x12345678);
}

static uint32_t
s2_read(struct fthd_softc *sc, uint32_t reg)
{
	return bus_space_read_4(sc->sc_s2t, sc->sc_s2h, reg);
}

static void
s2_write(struct fthd_softc *sc, uint32_t reg, uint32_t val)
{
	bus_space_write_4(sc->sc_s2t, sc->sc_s2h, reg, val);
	fthd_post(sc);
}

static uint32_t
isp_read(struct fthd_softc *sc, uint32_t reg)
{
	return bus_space_read_4(sc->sc_ispt, sc->sc_isph, reg);
}

static void
isp_write(struct fthd_softc *sc, uint32_t reg, uint32_t val)
{
	bus_space_write_4(sc->sc_ispt, sc->sc_isph, reg, val);
	fthd_post(sc);
}

/* Offsets into the chip's memory may come from the firmware. */
static bool
mem_ok(struct fthd_softc *sc, uint32_t off, size_t len)
{
	if (off <= FTHD_MEM_MAX && len <= FTHD_MEM_MAX - off)
		return true;
	aprint_error_dev(sc->sc_dev, "bad address %#x+%#zx from the firmware\n", off, len);
	return false;
}

static uint32_t
mem_read(struct fthd_softc *sc, uint32_t off)
{
	return bus_space_read_4(sc->sc_memt, sc->sc_memh, off);
}

static void
mem_write(struct fthd_softc *sc, uint32_t off, uint32_t val)
{
	bus_space_write_4(sc->sc_memt, sc->sc_memh, off, val);
}

static void
mem_copyout(struct fthd_softc *sc, uint32_t off, const void *buf, size_t len)
{
	const uint8_t *p = buf;
	uint32_t w;

	if (!mem_ok(sc, off, len))
		return;
	for (; len >= 4; off += 4, p += 4, len -= 4) {
		memcpy(&w, p, 4);
		mem_write(sc, off, w);
	}
	for (; len > 0; off++, p++, len--)
		bus_space_write_1(sc->sc_memt, sc->sc_memh, off, *p);
}

static void
mem_copyin(struct fthd_softc *sc, void *buf, uint32_t off, size_t len)
{
	uint8_t *p = buf;
	uint32_t w;

	if (!mem_ok(sc, off, len)) {
		memset(buf, 0, len);
		return;
	}
	for (; len >= 4; off += 4, p += 4, len -= 4) {
		w = mem_read(sc, off);
		memcpy(p, &w, 4);
	}
	for (; len > 0; off++, p++, len--)
		*p = bus_space_read_1(sc->sc_memt, sc->sc_memh, off);
}

/* At least this long; a tick is 10 ms. */
static void
fthd_sleep(int ms)
{
	kpause("fthd", false, mstohz(ms) + 1, NULL);
}

/* ---- the chip's memory ------------------------------------------------------------------------ */

/* First fit, in pages. 0 is where the firmware is, so it also says "no room". */
static uint32_t
fthd_mem_alloc(struct fthd_softc *sc, uint32_t size)
{
	struct fthd_mem *n, *m;
	uint32_t at = FTHD_FW_SIZE;

	if (size == 0 || size > FTHD_MEM_MAX)
		return 0;
	n = kmem_alloc(sizeof(*n), KM_SLEEP);
	n->size = roundup2(size, 4096);
	mutex_enter(&sc->sc_ring_lock);
	TAILQ_FOREACH(m, &sc->sc_memlist, link) {
		if (m->offset - at >= n->size)
			break;
		at = m->offset + m->size;
	}
	if (m == NULL && (at > FTHD_MEM_MAX || FTHD_MEM_MAX - at < n->size)) {
		mutex_exit(&sc->sc_ring_lock);
		kmem_free(n, sizeof(*n));
		aprint_error_dev(sc->sc_dev, "out of camera memory (%u bytes)\n", size);
		return 0;
	}
	n->offset = at;
	if (m != NULL)
		TAILQ_INSERT_BEFORE(m, n, link);
	else
		TAILQ_INSERT_TAIL(&sc->sc_memlist, n, link);
	mutex_exit(&sc->sc_ring_lock);
	return at;
}

static void
fthd_mem_free(struct fthd_softc *sc, uint32_t offset)
{
	struct fthd_mem *m;

	mutex_enter(&sc->sc_ring_lock);
	TAILQ_FOREACH(m, &sc->sc_memlist, link) {
		if (m->offset == offset) {
			TAILQ_REMOVE(&sc->sc_memlist, m, link);
			break;
		}
	}
	mutex_exit(&sc->sc_ring_lock);
	if (m != NULL)
		kmem_free(m, sizeof(*m));
}

static void
fthd_mem_free_all(struct fthd_softc *sc)
{
	struct fthd_mem *m;

	while ((m = TAILQ_FIRST(&sc->sc_memlist)) != NULL) {
		TAILQ_REMOVE(&sc->sc_memlist, m, link);
		kmem_free(m, sizeof(*m));
	}
}

/* ---- rings ------------------------------------------------------------------------------------ */

static uint32_t
ring_entry(const struct fthd_chan *c)
{
	return c->offset + c->idx * RING_ENTRY;
}

/* Is it our turn with this entry? */
static bool
ring_ours(struct fthd_softc *sc, const struct fthd_chan *c, uint32_t entry)
{
	return ((mem_read(sc, entry + RING_ADDR) & 1) != 0) != (c->type != 0);
}

/* Hands the next entry to the firmware. */
static int
ring_send(struct fthd_softc *sc, struct fthd_chan *c, uint32_t addr, uint32_t request,
    uint32_t response, uint32_t *entryp)
{
	uint32_t entry;

	KASSERT(mutex_owned(&sc->sc_ring_lock));
	entry = ring_entry(c);
	if (!ring_ours(sc, c, entry))
		return EAGAIN;
	c->idx = (c->idx + 1) % c->size;
	mem_write(sc, entry + RING_REQUEST, request);
	mem_write(sc, entry + RING_RESPONSE, response);
	bus_space_barrier(sc->sc_memt, sc->sc_memh, entry, RING_ENTRY, BUS_SPACE_BARRIER_WRITE);
	mem_write(sc, entry + RING_ADDR, addr | (c->type != 0));
	isp_write(sc, ISP_DOORBELL, 0x10 << c->source);
	if (entryp != NULL)
		*entryp = entry;
	return 0;
}

static void
ring_reply(struct fthd_softc *sc, struct fthd_chan *c, uint32_t addr, uint32_t response)
{
	mutex_enter(&sc->sc_ring_lock);
	(void)ring_send(sc, c, addr, 0, response, NULL);
	mutex_exit(&sc->sc_ring_lock);
}

/* One command: 8 bytes of header, then `reqlen` bytes; the answer comes back in the same place. */
static int
fthd_cmd(struct fthd_softc *sc, uint16_t op, void *buf, size_t reqlen, size_t resplen)
{
	uint32_t hdr[2] = { 0, op };
	uint32_t mem, entry;
	int error, i;

	KASSERT(mutex_owned(&sc->sc_lock));
	if (sc->sc_dead)
		return EIO;
	mem = fthd_mem_alloc(sc, sizeof(hdr) + MAX(reqlen, resplen));
	if (mem == 0)
		return ENOMEM;
	mem_copyout(sc, mem, hdr, sizeof(hdr));
	if (reqlen > 0)
		mem_copyout(sc, mem + sizeof(hdr), buf, reqlen);

	mutex_enter(&sc->sc_ring_lock);
	error = ring_send(sc, sc->sc_io, mem, reqlen + sizeof(hdr), resplen + sizeof(hdr), &entry);
	/* The power goes with the command: no answer to wait for. */
	if (error == 0 && op != CMD_POWER_DOWN) {
		for (i = 0; !ring_ours(sc, sc->sc_io, entry); i++) {
			if (i == 200) {
				error = ETIMEDOUT;
				break;
			}
			(void)cv_timedwait(&sc->sc_ring_cv, &sc->sc_ring_lock, MAX(mstohz(10), 1));
		}
		if (error == 0 && resplen > 0)
			mem_copyin(sc, buf, (mem_read(sc, entry + RING_ADDR) & ~3U) + sizeof(hdr),
			    resplen);
	}
	mutex_exit(&sc->sc_ring_lock);
	if (error == 0 && op != CMD_POWER_DOWN) {
		mem_copyin(sc, hdr, mem, sizeof(hdr));
		if (hdr[1] >> 16) {
			aprint_verbose_dev(sc->sc_dev, "command %#x: status %#x\n", op, hdr[1] >> 16);
			error = EIO;
		}
	} else if (error != 0) {
		aprint_error_dev(sc->sc_dev, "command %#x: error %d\n", op, error);
		sc->sc_dead = true;
	}
	fthd_mem_free(sc, mem);
	return error;
}

/* Most commands are a channel number, perhaps with one value. */
struct fthd_step {
	uint16_t	op;
	uint8_t		words;
	uint32_t	value;
};

static int
fthd_steps(struct fthd_softc *sc, const struct fthd_step *s, size_t n, bool all)
{
	uint32_t w[2];
	int error, first = 0;

	for (; n > 0; n--, s++) {
		w[0] = 0;
		w[1] = s->value;
		error = fthd_cmd(sc, s->op, w, s->words * 4,
		    s->op == CMD_CH_START || s->op == CMD_CH_STOP ? 0 : s->words * 4);
		if (error != 0 && first == 0)
			first = error;
		if (error != 0 && !all)
			break;
	}
	return first;
}

/* ---- messages from the firmware ---------------------------------------------------------------- */

static void
fthd_firmware_says(struct fthd_softc *sc, uint32_t addr, uint32_t len)
{
	char msg[256];
	uint32_t i;

	if (addr == 0 || len == 0)
		return;
	len = MIN(len, sizeof(msg) - 1);
	mem_copyin(sc, msg, addr, len);
	for (i = 0; i < len && msg[i] != '\0' && msg[i] != '\n'; i++)
		if (msg[i] < ' ' || msg[i] > '~')
			msg[i] = ' ';
	msg[i] = '\0';
	if (i > 0)
		aprint_verbose_dev(sc->sc_dev, "firmware: %s\n", msg);
}

static void
fthd_firmware_malloc(struct fthd_softc *sc, uint32_t addr, uint32_t size)
{
	uint32_t mem = 0;

	if (addr != 0)
		fthd_mem_free(sc, addr - 64);
	else if (size != 0 && size < FTHD_MEM_MAX && (mem = fthd_mem_alloc(sc, size + 64)) != 0)
		mem += 64;
	ring_reply(sc, sc->sc_malloc, mem, 0);
}

/* Gives every idle buffer to the camera. */
static void
fthd_queue_buffers(struct fthd_softc *sc)
{
	struct fthd_dma_list list;
	struct fthd_buf *b;
	int i;

	mutex_enter(&sc->sc_ring_lock);
	for (i = 0; i < FTHD_NBUF && sc->sc_streaming; i++) {
		b = &sc->sc_buf[i];
		if (b->state != BUF_IDLE)
			continue;
		memset(&list, 0, sizeof(list));
		list.field0 = 1;
		list.count = 1;
		list.desc[0].addr[0] = 0xc0000000 | (i * FTHD_BUF_SLOTS) << 12;
		list.desc[0].count = 1;
		list.desc[0].pool = 2;
		list.desc[0].tag[0] = i;
		bus_dmamap_sync(sc->sc_dmat, b->map, 0, b->size, BUS_DMASYNC_PREREAD);
		mem_copyout(sc, b->desc, &list, sizeof(list));
		if (ring_send(sc, sc->sc_h2t, b->desc, sizeof(list), 0x30000000, NULL) != 0)
			break;		/* full; tried again with the next picture */
		b->state = BUF_QUEUED;
	}
	mutex_exit(&sc->sc_ring_lock);
}

static void
fthd_pictures(struct fthd_softc *sc, uint32_t addr, uint32_t response)
{
	struct video_payload payload;
	struct fthd_dma_list list;
	struct fthd_buf *b;
	uint32_t i, tag;
	bool show;

	mem_copyin(sc, &list, addr & ~3U, sizeof(list));
	for (i = 0; i < MIN(list.count, __arraycount(list.desc)); i++) {
		tag = list.desc[i].tag[0];
		if (tag >= FTHD_NBUF)
			continue;
		b = &sc->sc_buf[tag];
		mutex_enter(&sc->sc_ring_lock);
		if (b->state != BUF_QUEUED) {
			mutex_exit(&sc->sc_ring_lock);
			continue;
		}
		b->state = BUF_COPY;
		show = sc->sc_streaming;
		mutex_exit(&sc->sc_ring_lock);
		if (show) {
			bus_dmamap_sync(sc->sc_dmat, b->map, 0, b->size, BUS_DMASYNC_POSTREAD);
			payload.data = b->data;
			payload.size = b->size;
			payload.frameno = sc->sc_frameno;
			payload.end_of_frame = true;
			sc->sc_frameno ^= 1;
			video_submit_payload(sc->sc_video, &payload);
		}
		mutex_enter(&sc->sc_ring_lock);
		b->state = BUF_IDLE;
		cv_broadcast(&sc->sc_ring_cv);
		mutex_exit(&sc->sc_ring_lock);
	}
	ring_reply(sc, sc->sc_t2h, (response & 0x10000000) ? addr : 0, 0x80000000);
	fthd_queue_buffers(sc);
}

static void
fthd_channel(struct fthd_softc *sc, struct fthd_chan *c)
{
	uint32_t entry, addr, request, response;
	u_int n;

	if (c == sc->sc_io || c == sc->sc_h2t || c == sc->sc_debug) {
		mutex_enter(&sc->sc_ring_lock);
		cv_broadcast(&sc->sc_ring_cv);
		mutex_exit(&sc->sc_ring_lock);
		return;
	}
	/* Every message is answered, which moves on to the next entry. */
	for (n = 0; n < c->size; n++) {
		entry = ring_entry(c);
		if (!ring_ours(sc, c, entry))
			break;
		addr = mem_read(sc, entry + RING_ADDR);
		request = mem_read(sc, entry + RING_REQUEST);
		response = mem_read(sc, entry + RING_RESPONSE);
		if (c == sc->sc_malloc) {
			fthd_firmware_malloc(sc, addr & ~3U, request);
		} else if (c == sc->sc_t2h) {
			fthd_pictures(sc, addr, response);
		} else {
			if (c == sc->sc_terminal)
				fthd_firmware_says(sc, addr & ~3U, request);
			ring_reply(sc, c, 0, 0);
		}
	}
}

static void
fthd_service(struct fthd_softc *sc)
{
	uint32_t pending, i;
	int rounds;

	for (rounds = 0; rounds < 100; rounds++) {
		pending = isp_read(sc, ISP_IRQ_STATUS) & ISP_IRQ_CHANNELS;
		if (pending == 0)
			break;
		pci_conf_write(sc->sc_pc, sc->sc_tag, FTHD_CONF_INTMASK, 0);
		isp_write(sc, ISP_IRQ_CLEAR, pending);
		pci_conf_write(sc->sc_pc, sc->sc_tag, FTHD_CONF_INTSTS, FTHD_CONF_INT);
		for (i = 0; i < sc->sc_nchan; i++)
			if (pending & (0x10 << sc->sc_chan[i].source))
				fthd_channel(sc, &sc->sc_chan[i]);
		pci_conf_write(sc->sc_pc, sc->sc_tag, FTHD_CONF_INTMASK, FTHD_CONF_INT);
	}
}

static void
fthd_thread(void *arg)
{
	struct fthd_softc *sc = arg;

	mutex_enter(&sc->sc_intr_lock);
	while (!sc->sc_thread_exit) {
		/* The timeout is for an interrupt that got lost. */
		if (!sc->sc_intr_pending)
			(void)cv_timedwait(&sc->sc_intr_cv, &sc->sc_intr_lock, hz / 5);
		sc->sc_intr_pending = false;
		mutex_exit(&sc->sc_intr_lock);
		fthd_service(sc);
		mutex_enter(&sc->sc_intr_lock);
	}
	mutex_exit(&sc->sc_intr_lock);
	kthread_exit(0);
}

static int
fthd_intr(void *arg)
{
	struct fthd_softc *sc = arg;

	/* Only this device has the interrupt (MSI). */
	mutex_enter(&sc->sc_intr_lock);
	sc->sc_intr_pending = true;
	cv_signal(&sc->sc_intr_cv);
	mutex_exit(&sc->sc_intr_lock);
	return 1;
}

/* ---- starting the chip -------------------------------------------------------------------------- */

static void
fthd_no_aspm(pci_chipset_tag_t pc, pcitag_t tag)
{
	pcireg_t reg;
	int off;

	if (!pci_get_capability(pc, tag, PCI_CAP_PCIEXPRESS, &off, NULL))
		return;
	reg = pci_conf_read(pc, tag, off + PCIE_LCSR);
	pci_conf_write(pc, tag, off + PCIE_LCSR,
	    reg & ~(PCIE_LCSR_ASPM_L0S | PCIE_LCSR_ASPM_L1 | PCIE_LCSR_ENCLKPM));
}

static void
fthd_pci_start(struct fthd_softc *sc)
{
	device_t br = device_parent(device_parent(sc->sc_dev));
	pcireg_t csr;

	(void)pci_set_powerstate(sc->sc_pc, sc->sc_tag, PCI_PMCSR_STATE_D0);
	csr = pci_conf_read(sc->sc_pc, sc->sc_tag, PCI_COMMAND_STATUS_REG) & 0xffff;
	pci_conf_write(sc->sc_pc, sc->sc_tag, PCI_COMMAND_STATUS_REG,
	    csr | PCI_COMMAND_MEM_ENABLE | PCI_COMMAND_MASTER_ENABLE);
	/* A link that naps hangs the chip while it streams. The device's end first. */
	fthd_no_aspm(sc->sc_pc, sc->sc_tag);
	if (br != NULL && device_is_a(br, "ppb")) {
		struct ppb_softc *ppb = device_private(br);

		fthd_no_aspm(ppb->sc_pc, ppb->sc_tag);
	}
}

static void
fthd_pci_stop(struct fthd_softc *sc)
{
	pcireg_t csr;

	csr = pci_conf_read(sc->sc_pc, sc->sc_tag, PCI_COMMAND_STATUS_REG) & 0xffff;
	pci_conf_write(sc->sc_pc, sc->sc_tag, PCI_COMMAND_STATUS_REG,
	    csr & ~PCI_COMMAND_MASTER_ENABLE);
}

/* Slots nobody uses lead to a page of our own, not to physical page 0. */
static void
fthd_slots_clear(struct fthd_softc *sc, int first, int n)
{
	uint32_t page = sc->sc_scratch_map->dm_segs[0].ds_addr >> 12;

	for (; n > 0; n--, first++)
		s2_write(sc, S2_IOMMU(first), page);
}

static int
fthd_wait_s2(struct fthd_softc *sc, uint32_t reg, uint32_t bit, int us, int tries, const char *what)
{
	for (; tries > 0; tries--) {
		if (s2_read(sc, reg) & bit)
			return 0;
		DELAY(us);
	}
	aprint_error_dev(sc->sc_dev, "%s: no lock\n", what);
	return EIO;
}

static int
fthd_ddr_cmd(struct fthd_softc *sc, uint32_t cmd, int us, int tries)
{
	s2_write(sc, 0x2014, cmd);
	for (; tries > 0; tries--) {
		if ((s2_read(sc, S2_DDR_STATUS) & S2_DDR_BUSY) == 0)
			return 0;
		DELAY(us);
	}
	aprint_error_dev(sc->sc_dev, "memory controller stays busy (%#x)\n", cmd);
	return EBUSY;
}

static int
fthd_link_init(struct fthd_softc *sc)
{
	uint32_t reg;

	s2_write(sc, 0xd000, s2_read(sc, 0xd000) | 0x10);
	s2_write(sc, 0xd120, 0x1804);
	s2_write(sc, 0xd124, 0xac5800);
	s2_write(sc, 0xd120, 0x1804);
	reg = s2_read(sc, 0xd124);
	if (reg != 0xac5800) {
		aprint_error_dev(sc->sc_dev, "PCIe link: %#x\n", reg);
		return EIO;
	}
	s2_write(sc, 0xd128, 0x1f08);
	s2_write(sc, 0xd12c, 0x80008610);
	s2_write(sc, 0xd128, 0x1608);
	s2_write(sc, 0xd12c, 0x8000fc00);
	s2_write(sc, 0xd128, 0x1f08);
	s2_write(sc, 0xd12c, 0x80008610);
	s2_write(sc, 0xd128, 0x1708);
	s2_write(sc, 0xd12c, 0x800005bf);
	return 0;
}

/* The chip's own DRAM, 450 MHz, "model 4". */
static int
fthd_ddr_init(struct fthd_softc *sc)
{
	uint32_t reg, step, fine, coarse;
	int error, i;

	for (reg = 0x1100; reg <= 0x111c; reg += 4)
		s2_write(sc, reg, 0x203);

	reg = s2_read(sc, 0x9c);
	s2_write(sc, 0x9c, reg & 0xfffffcff);
	s2_write(sc, 0x9c, reg | 0x300);

	/* main PLL */
	if (s2_read(sc, S2_REFCLK) & S2_REFCLK_25MHZ) {
		s2_write(sc, 0x510, 0x0048007d);
		s2_write(sc, 0x24, 0x19280904);
	} else {
		s2_write(sc, 0x20, 0x04b00000);
		s2_write(sc, 0x24, 0x14280904);
	}
	s2_write(sc, 0x2c, 0x40);
	s2_write(sc, 0x2c, 0);
	s2_write(sc, 0x100, 0xbcbc1500);
	s2_write(sc, 0x14, 0);
	fthd_sleep(10);
	s2_write(sc, 0x14, 3);
	error = fthd_wait_s2(sc, S2_PLL_STATUS, S2_PLL_LOCKED, 10, 10000, "main PLL");
	if (error)
		return error;
	s2_write(sc, 0xa8, s2_read(sc, 0xa8) | 1);
	fthd_sleep(10);

	/* DDR PHY soft reset */
	s2_write(sc, 0xa8, 0x281);
	s2_write(sc, 0x9c, 0xfffff);
	fthd_sleep(10);
	s2_write(sc, 0x9c, 0xffbff);

	s2_write(sc, 0x2ba4, 2);
	s2_write(sc, 0x2ba8, 2);
	s2_write(sc, 0x20f8, 0x3f4);		/* no frequency changes by the hardware */

	/* DDR PLLs */
	s2_write(sc, 0x2434, 0x40);
	s2_write(sc, 0x2438, 0x10000000);
	s2_write(sc, 0x2424, 4);
	s2_write(sc, 0x2430, 0x1f37291);
	error = fthd_wait_s2(sc, 0x2444, __BIT(13), 10, 10000, "DDR PLL, stage 1");
	if (error)
		return error;
	s2_write(sc, 0x2430, 0x1f37205);
	error = fthd_wait_s2(sc, 0x241c, __BIT(10), 10, 10000, "DDR PLL, stage 2");
	if (error)
		return error;
	fthd_sleep(10);
	s2_write(sc, 0x281c, 0x0c10);
	s2_write(sc, 0x2814, 0x0010);
	error = fthd_wait_s2(sc, 0x2810, __BIT(0), 10, 10000, "DDR PLL, stage 3");
	if (error)
		return error;

	s2_write(sc, 0x20a0, 0x10737545);
	s2_write(sc, 0x20a4, 0x12643173);
	s2_write(sc, 0x20a8, 0xff3f);
	s2_write(sc, 0x20b0, 0x46a00c2);
	s2_write(sc, 0x2118, 0x101f);
	s2_write(sc, 0x2820, 0x1c0);
	s2_write(sc, 0x28b0, 0x2159518);
	s2_write(sc, 0x28b4, 0x108307);
	s2_write(sc, 0x28b0, 0x2159559);
	error = fthd_wait_s2(sc, 0x28b8, __BIT(0), 10, 10000, "DDR straps");
	if (error)
		return error;

	s2_write(sc, 0x281c, (s2_read(sc, 0x281c) & 0xffffc700) | 0x810);
	s2_write(sc, 0x2814, s2_read(sc, 0x2814) & 0xfffffffd);
	error = fthd_wait_s2(sc, 0x2810, __BIT(0), 1, 100, "DDR PLL at full speed");
	if (error)
		return error;

	/* delay lines, calibrated twice */
	s2_write(sc, S2_VDL_CTL, 0);
	s2_write(sc, S2_VDL_CTL, 0x103);
	(void)fthd_wait_s2(sc, S2_VDL_STATUS, __BIT(0), 1, 100, "first delay calibration");
	s2_write(sc, S2_VDL_CTL, 0);
	s2_write(sc, S2_VDL_CTL, 0);
	s2_write(sc, S2_VDL_CTL, 0x200);
	(void)fthd_wait_s2(sc, S2_VDL_STATUS, __BIT(0), 1, 1000, "second delay calibration");
	reg = s2_read(sc, S2_VDL_STATUS);
	if (reg & 2)
		step = (reg & 0xffc) >> 2;
	else
		step = ((1000000 / 450) * 0x4ec4ec4fU) >> 22;
	fine = s2_read(sc, 0x2854);
	if ((fine & 2) == 0) {
		s2_write(sc, 0x2834, ((fine >> 8) & 0x3f) | 0x10100);
		coarse = 0x10000;
		step = (step >> 4) * 3;
		if (step > 10)
			coarse = (((step + 118) >> 1) & 0x3f) | 0x10000;
		s2_write(sc, 0x2830, coarse);
	}

	/* virtual termination, drive strength, read and write timing */
	s2_write(sc, 0x2864, 0x1cf7fff);
	s2_write(sc, 0x2868, 0x77fff);
	s2_write(sc, 0x285c, 4);
	s2_write(sc, 0x283c, 0xc0fff);
	s2_write(sc, 0x2840, 2);
	s2_write(sc, 0x2ba4, 2);
	s2_write(sc, 0x2b60, 6);		/* 2222 ps a cycle, over 900 */
	s2_write(sc, 0x2b64, 2);
	s2_write(sc, 0x2bac, 3);
	s2_write(sc, 0x2ba0, s2_read(sc, 0x2ba0) & 0xff0fffff);
	DELAY(500);

	s2_write(sc, 0x2004, 0);
	fthd_sleep(10);
	error = fthd_ddr_cmd(sc, 0xab0a, 10, 10000);
	if (error)
		return error;
	fthd_sleep(10);
	s2_write(sc, 0x3204, 0);
	s2_write(sc, 0x3208, 0x1fffffff);
	s2_write(sc, 0x3200, 0x1040);

	/* mode registers again */
	if (fthd_ddr_cmd(sc, 0x02000802, 5, 500) == 0 && fthd_ddr_cmd(sc, 0x3, 5, 500) == 0 &&
	    fthd_ddr_cmd(sc, 0x1, 5, 500) == 0)
		(void)fthd_ddr_cmd(sc, 0x17003000, 5, 500);
	s2_write(sc, 0x2014, 0x20000);
	s2_write(sc, 0x2008, 1);

	/* Does it hold what is written? */
	for (i = 0, reg = 0x12345678; i < 128; i++, reg = reg * 1664525 + 1013904223)
		mem_write(sc, i * 4, reg);
	for (i = 0, reg = 0x12345678; i < 128; i++, reg = reg * 1664525 + 1013904223) {
		uint32_t got = mem_read(sc, i * 4);

		if (got != reg) {
			aprint_error_dev(sc->sc_dev, "camera memory: wrote %#x, read %#x at %#x\n",
			    reg, got, i * 4);
			return EIO;
		}
	}
	return 0;
}

/* The sensor's power hangs off the SMC; ACPI knows how. */
static void
fthd_sensor_power(struct fthd_softc *sc)
{
	struct acpi_devnode *ad;
	ACPI_OBJECT arg, *res;
	ACPI_OBJECT_LIST args = { .Count = 1, .Pointer = &arg };
	ACPI_BUFFER buf = { .Length = ACPI_ALLOCATE_BUFFER, .Pointer = NULL };
	ACPI_STATUS rv;

	ad = acpi_pcidev_find(0, sc->sc_bus, sc->sc_devno, sc->sc_func);
	if (ad == NULL) {
		aprint_verbose_dev(sc->sc_dev, "no ACPI node, sensor power left as it is\n");
		return;
	}
	arg.Type = ACPI_TYPE_INTEGER;
	arg.Integer.Value = 1;
	rv = AcpiEvaluateObject(ad->ad_handle, "CMPE", &args, &buf);
	res = buf.Pointer;
	if (ACPI_FAILURE(rv))
		aprint_verbose_dev(sc->sc_dev, "sensor power: %s\n", AcpiFormatException(rv));
	else if (res == NULL || res->Type != ACPI_TYPE_INTEGER || res->Integer.Value != 0)
		aprint_verbose_dev(sc->sc_dev, "sensor power: unexpected answer\n");
	if (ACPI_SUCCESS(rv) && buf.Pointer != NULL)
		ACPI_FREE(buf.Pointer);
	fthd_sleep(100);
}

/* Copies a file from /libdata/firmware/fthd into the chip; at 0, or where there is room. */
static int
fthd_load(struct fthd_softc *sc, const char *name, uint32_t *offp, uint32_t *sizep)
{
	firmware_handle_t fh;
	uint8_t *data;
	off_t size;
	uint32_t off = 0;
	int error;

	error = firmware_open("fthd", name, &fh);
	if (error)
		return error;
	size = firmware_get_size(fh);
	if (size <= 0 || size > FTHD_FW_SIZE) {
		firmware_close(fh);
		return EFBIG;
	}
	data = firmware_malloc(size);
	error = firmware_read(fh, 0, data, size);
	firmware_close(fh);
	if (error == 0 && offp != NULL && (off = fthd_mem_alloc(sc, size)) == 0)
		error = ENOMEM;
	if (error == 0) {
		mem_copyout(sc, off, data, size);
		(void)mem_read(sc, off);	/* pushes the writes out */
	}
	firmware_free(data, size);
	if (offp != NULL)
		*offp = off;
	if (sizep != NULL)
		*sizep = size;
	return error;
}

static int
fthd_wait_firmware(struct fthd_softc *sc, const char *what)
{
	int i;

	for (i = 0; i < 300; i++) {
		if (isp_read(sc, ISP_IRQ_STATUS) & ISP_IRQ_CHANNELS)
			return 0;
		fthd_sleep(1);
	}
	aprint_error_dev(sc->sc_dev, "firmware: no %s\n", what);
	return EIO;
}

static int
fthd_channels(struct fthd_softc *sc, uint32_t table, uint32_t n)
{
	struct {
		const char *name;
		struct fthd_chan **chan;
	} want[] = {
		{ "TERMINAL", &sc->sc_terminal }, { "IO", &sc->sc_io }, { "DEBUG", &sc->sc_debug },
		{ "BUF_H2T", &sc->sc_h2t }, { "BUF_T2H", &sc->sc_t2h },
		{ "SHAREDMALLOC", &sc->sc_malloc }, { "IO_T2H", &sc->sc_io_t2h },
	};
	struct {
		char name[64];
		uint32_t type, source, size, offset;
	} info;
	struct fthd_chan *c;
	uint32_t i, j;

	for (j = 0; j < __arraycount(want); j++)
		*want[j].chan = NULL;
	for (i = 0; i < n; i++) {
		mem_copyin(sc, &info, table + i * 256, sizeof(info));
		info.name[sizeof(info.name) - 1] = '\0';
		if (info.source > 3 || info.size == 0 || info.size > 0x10000 ||
		    !mem_ok(sc, info.offset, info.size * RING_ENTRY)) {
			aprint_error_dev(sc->sc_dev, "firmware: bad channel %u\n", i);
			return EIO;
		}
		c = &sc->sc_chan[i];
		c->type = info.type;
		c->source = info.source;
		c->size = info.size;
		c->offset = info.offset;
		c->idx = 0;
		for (j = 0; j < __arraycount(want); j++)
			if (strcasecmp(info.name, want[j].name) == 0)
				*want[j].chan = c;
		if (c->type != 0)
			continue;
		for (j = 0; j < c->size; j++) {
			mem_write(sc, c->offset + j * RING_ENTRY + RING_ADDR, 1);
			mem_write(sc, c->offset + j * RING_ENTRY + RING_REQUEST, 0);
			mem_write(sc, c->offset + j * RING_ENTRY + RING_RESPONSE, 0);
		}
	}
	sc->sc_nchan = n;
	for (j = 0; j < __arraycount(want); j++) {
		if (*want[j].chan == NULL) {
			aprint_error_dev(sc->sc_dev, "firmware: no channel %s\n", want[j].name);
			return EIO;
		}
	}
	return 0;
}

static int
fthd_firmware_boot(struct fthd_softc *sc)
{
	const uint32_t args[3] = { 2, 0, 0 };
	uint32_t reg, nchan, queue_size, heap_size, queue, heap, fwargs;
	int error, i;

	error = fthd_load(sc, "firmware.bin", NULL, NULL);
	if (error) {
		aprint_error_dev(sc->sc_dev, "/libdata/firmware/fthd/firmware.bin: error %d\n", error);
		return error;
	}
	fthd_sensor_power(sc);

	for (reg = ISP_FW_CHAN; reg <= ISP_FW_ARGS; reg += 4)
		isp_write(sc, reg, 0);
	isp_write(sc, ISP_IRQ_CLEAR, 0xffffffff);
	for (reg = 0x128; reg <= 0x220; reg += 8) {
		isp_write(sc, reg, 0xffffffff);
		isp_write(sc, reg + 4, 0);
	}
	isp_write(sc, ISP_CPU_CTL, 0x80000000);
	isp_write(sc, ISP_CPU_RUN, 1);
	error = fthd_wait_firmware(sc, "sign of life");
	if (error)
		return error;
	isp_write(sc, ISP_IRQ_CLEAR, 0xffffffff);

	nchan = isp_read(sc, ISP_FW_CHAN);
	queue_size = isp_read(sc, ISP_FW_QUEUE) + 1;
	heap_size = isp_read(sc, ISP_FW_HEAP_SIZE);
	aprint_verbose_dev(sc->sc_dev, "firmware up: %u channels, queue %u, heap %u\n",
	    nchan, queue_size, heap_size);
	if (nchan == 0 || nchan > FTHD_NCHAN || heap_size == 0 || heap_size > 0x400000) {
		aprint_error_dev(sc->sc_dev, "firmware: %u channels, heap %u?\n", nchan, heap_size);
		return EIO;
	}
	heap_size = MAX(heap_size, 0x1000);
	queue = fthd_mem_alloc(sc, queue_size);
	heap = fthd_mem_alloc(sc, heap_size);
	fwargs = fthd_mem_alloc(sc, sizeof(args));
	if (queue == 0 || heap == 0 || fwargs == 0)
		return ENOMEM;
	mem_copyout(sc, fwargs, args, sizeof(args));
	isp_write(sc, ISP_FW_CHAN, 0);
	isp_write(sc, ISP_FW_QUEUE, queue);
	isp_write(sc, ISP_FW_SIZE, FTHD_FW_SIZE);
	isp_write(sc, ISP_FW_HEAP_SIZE, 0x10000000 - FTHD_FW_SIZE);
	isp_write(sc, ISP_FW_HEAP_ADDR, heap);
	isp_write(sc, ISP_FW_HEAP_SIZE2, heap_size);
	isp_write(sc, ISP_FW_ARGS, fwargs);
	isp_write(sc, ISP_DOORBELL, 0x10);
	error = fthd_wait_firmware(sc, "list of channels");
	if (error)
		return error;
	error = fthd_channels(sc, isp_read(sc, ISP_FW_CHAN), nchan);
	if (error)
		return error;

	isp_write(sc, ISP_FW_HEAP_SIZE, ISP_FW_MAGIC);
	for (i = 0; i < 300; i++) {
		if (isp_read(sc, ISP_FW_HEAP_SIZE) == 0)
			return 0;
		fthd_sleep(1);
	}
	aprint_error_dev(sc->sc_dev, "firmware: not ready\n");
	return EIO;
}

/* Colour and lens calibration, by sensor. The camera works without. */
static void
fthd_set_file(struct fthd_softc *sc, uint16_t id0, uint16_t id1)
{
	const char *name, *model;
	uint32_t cmd[3];

	switch (id1) {
	case 0x0164: name = "8221_01XX.dat"; break;
	case 0x0190: name = "1222_01XX.dat"; break;
	case 0x0248: name = (id0 >> 4) == 5 ? "1575_01XX.dat" : "1571_01XX.dat"; break;
	case 0x8830: name = "9112_01XX.dat"; break;
	case 0x9770:
		model = pmf_get_platform("system-product");
		if (model != NULL && strncmp(model, "MacBookAir", 10) == 0)
			name = "1771_01XX.dat";
		else
			name = id0 == 4 ? "1874_01XX.dat" : "1871_01XX.dat";
		break;
	case 0x9774:
		name = id0 == 4 ? "1674_01XX.dat" : id0 == 5 ? "1675_01XX.dat" : "1671_01XX.dat";
		break;
	default:
		name = NULL;
		break;
	}
	cmd[0] = 0;
	if (name == NULL || fthd_load(sc, name, &cmd[1], &cmd[2]) != 0) {
		aprint_verbose_dev(sc->sc_dev, "sensor %04x %04x: no calibration (%s)\n", id0, id1,
		    name != NULL ? name : "unknown sensor");
		return;
	}
	if (fthd_cmd(sc, CMD_CH_SET_FILE_LOAD, cmd, sizeof(cmd), 0) == 0)
		aprint_verbose_dev(sc->sc_dev, "sensor %04x %04x: %s\n", id0, id1, name);
}

static int
fthd_firmware_start(struct fthd_softc *sc)
{
	uint8_t buf[160];
	uint32_t one = 1;
	uint16_t id0, id1;
	int error;

	error = fthd_cmd(sc, CMD_START, NULL, 0, 0);
	if (error)
		return error;
	error = fthd_cmd(sc, CMD_PRINT_ENABLE, &one, sizeof(one), 0);
	if (error)
		return error;
	memset(buf, 0, sizeof(buf));
	error = fthd_cmd(sc, CMD_CONFIG_GET, buf, 32, 32);
	if (error)
		return error;
	memset(buf, 0, sizeof(buf));
	error = fthd_cmd(sc, CMD_CH_INFO_GET, buf, 158, 158);
	if (error)
		return error;
	id0 = le16dec(buf + 0x10);
	id1 = le16dec(buf + 0x18);
	sc->sc_nsensor = le32dec(buf + 0x58);
	if (sc->sc_nsensor == 0) {
		aprint_error_dev(sc->sc_dev, "firmware: no sensor\n");
		return ENXIO;
	}

	/* The sensor's size leads the answer. */
	sc->sc_sensor_w = FTHD_MAX_W;
	sc->sc_sensor_h = FTHD_MAX_H;
	memset(buf, 0, sizeof(buf));
	if (fthd_cmd(sc, CMD_CH_CAMERA_CONFIG, buf, 96, 96) == 0 &&
	    le16dec(buf + 8) >= FTHD_MIN_W && le16dec(buf + 10) >= FTHD_MIN_H) {
		sc->sc_sensor_w = MIN(le16dec(buf + 8), FTHD_MAX_W);
		sc->sc_sensor_h = MIN(le16dec(buf + 10), FTHD_MAX_H);
	}
	aprint_verbose_dev(sc->sc_dev, "sensor %ux%u\n", sc->sc_sensor_w, sc->sc_sensor_h);
	fthd_set_file(sc, id0, id1);
	return sc->sc_dead ? EIO : 0;
}

static void
fthd_hw_stop(struct fthd_softc *sc)
{
	static const uint32_t ones[] = {
		0xc0008, 0xc000c, 0xc0010, 0xc100c, 0xc1014, 0xc101c, 0xc1024,
	};
	uint32_t reg, i;

	KASSERT(mutex_owned(&sc->sc_lock));
	mutex_enter(&sc->sc_ring_lock);
	sc->sc_streaming = false;
	mutex_exit(&sc->sc_ring_lock);
	sc->sc_running = false;
	if (sc->sc_thread != NULL) {
		if (fthd_cmd(sc, CMD_STOP, NULL, 0, 0) == 0) {
			isp_write(sc, ISP_FW_CHAN, 0xf7fbdff9);
			(void)fthd_cmd(sc, CMD_POWER_DOWN, NULL, 0, 0);
			for (i = 0; i < 100; i++) {
				if (isp_read(sc, ISP_FW_CHAN) == ISP_FW_MAGIC)
					break;
				fthd_sleep(1);
			}
			if (i == 100)
				aprint_error_dev(sc->sc_dev, "firmware: no goodbye\n");
		}
		isp_write(sc, ISP_IRQ_ENABLE, 0);
		pci_conf_write(sc->sc_pc, sc->sc_tag, FTHD_CONF_INTMASK, 0);
		mutex_enter(&sc->sc_intr_lock);
		sc->sc_thread_exit = true;
		cv_signal(&sc->sc_intr_cv);
		mutex_exit(&sc->sc_intr_lock);
		(void)kthread_join(sc->sc_thread);
		sc->sc_thread = NULL;
	}
	isp_write(sc, ISP_CPU_RUN, 0);
	isp_write(sc, ISP_IRQ_ENABLE, 0);
	isp_write(sc, 0xc1004, 0);
	for (i = 0; i < __arraycount(ones); i++)
		isp_write(sc, ones[i], 0xffffffff);
	DELAY(1000);
	for (reg = 0xc0000; reg <= 0xc0024; reg += 4)
		isp_write(sc, reg, 0);
	isp_write(sc, ISP_IRQ_CLEAR, 0xffffffff);
	isp_write(sc, ISP_DOORBELL, 0);
	/* From here it cannot write to our memory, whatever state it is in. */
	fthd_pci_stop(sc);
	fthd_mem_free_all(sc);
	sc->sc_nchan = 0;
}

static int
fthd_hw_start(struct fthd_softc *sc)
{
	int error;

	KASSERT(mutex_owned(&sc->sc_lock));
	sc->sc_dead = false;
	sc->sc_nchan = 0;
	fthd_pci_start(sc);
	if (s2_read(sc, 0xd000) == 0xffffffff) {
		aprint_error_dev(sc->sc_dev, "the camera is not on the bus\n");
		fthd_pci_stop(sc);
		return ENXIO;
	}
	fthd_slots_clear(sc, 0, FTHD_NSLOT);
	error = fthd_link_init(sc);
	if (error == 0)
		error = fthd_ddr_init(sc);
	if (error == 0) {
		s2_write(sc, 0xd108, 8);
		s2_write(sc, 0xd104, 0xc);
		isp_write(sc, ISP_CPU_RUN, 0);
		error = fthd_firmware_boot(sc);
	}
	if (error == 0) {
		sc->sc_thread_exit = false;
		sc->sc_intr_pending = true;
		error = kthread_create(PRI_NONE, KTHREAD_MPSAFE | KTHREAD_MUSTJOIN, NULL, fthd_thread,
		    sc, &sc->sc_thread, "%s", device_xname(sc->sc_dev));
		if (error)
			sc->sc_thread = NULL;
	}
	if (error == 0) {
		isp_write(sc, ISP_IRQ_ENABLE, 0xf8);
		pci_conf_write(sc->sc_pc, sc->sc_tag, FTHD_CONF_INTMASK, FTHD_CONF_INT);
		error = fthd_firmware_start(sc);
	}
	if (error)
		fthd_hw_stop(sc);
	else
		sc->sc_running = true;
	return error;
}

/* ---- pictures ----------------------------------------------------------------------------------- */

static void
fthd_buf_free(struct fthd_softc *sc, struct fthd_buf *b)
{
	if (b->loaded)
		bus_dmamap_unload(sc->sc_dmat, b->map);
	if (b->map != NULL)
		bus_dmamap_destroy(sc->sc_dmat, b->map);
	if (b->data != NULL)
		kmem_free(b->data, b->size);
	memset(b, 0, sizeof(*b));
}

static int
fthd_buf_alloc(struct fthd_softc *sc, int n, size_t size)
{
	struct fthd_buf *b = &sc->sc_buf[n];
	int slot = n * FTHD_BUF_SLOTS;
	bus_addr_t pa;
	int error, i;

	KASSERT(size <= FTHD_BUF_SLOTS * 4096);
	b->state = BUF_IDLE;
	b->size = size;
	b->data = kmem_zalloc(size, KM_SLEEP);
	error = bus_dmamap_create(sc->sc_dmat, size, howmany(size, PAGE_SIZE) + 1, size, 0,
	    BUS_DMA_WAITOK, &b->map);
	if (error) {
		b->map = NULL;
		return error;
	}
	error = bus_dmamap_load(sc->sc_dmat, b->map, b->data, size, NULL, BUS_DMA_WAITOK | BUS_DMA_READ);
	if (error)
		return error;
	b->loaded = true;
	b->desc = fthd_mem_alloc(sc, sizeof(struct fthd_dma_list));
	if (b->desc == 0)
		return ENOMEM;
	for (i = 0; i < b->map->dm_nsegs; i++) {
		pa = b->map->dm_segs[i].ds_addr;
		if (pa & 0xfff)
			return EFAULT;
		for (; pa < b->map->dm_segs[i].ds_addr + b->map->dm_segs[i].ds_len; pa += 4096)
			s2_write(sc, S2_IOMMU(slot++), pa >> 12);
	}
	return 0;
}

static int
fthd_channel_start(struct fthd_softc *sc)
{
	static const struct fthd_step setup[] = {
		{ CMD_CH_RECYCLE_MODE, 2, 1 },
		{ CMD_CH_RECYCLE_START, 2, 0 },
		{ CMD_CH_AE_METERING, 2, 3 },
		{ CMD_CH_DRC_START, 1, 0 },
		{ CMD_CH_TONE_START, 1, 0 },
		{ CMD_CH_AE_SPEED, 2, 60 },
		{ CMD_CH_AE_STABILITY, 2, 75 },
		{ CMD_CH_AE_TO_STABLE, 2, 8 },
		{ CMD_CH_SIF_FORMAT, 2, 0x0101 },
		{ CMD_CH_ERR_HANDLE, 2, 0x10002 },
		{ CMD_CH_FACE_ENABLE, 1, 0 },		/* exposure follows faces */
		{ CMD_CH_FACE_START, 1, 0 },
		{ CMD_CH_AE_FPS_MAX, 2, FTHD_FPS * 256 },
		{ CMD_CH_AE_FPS_MIN, 2, FTHD_FPS * 256 },
		{ CMD_CH_TEMPORAL_START, 1, 0 },
		{ CMD_CH_MOTION_START, 1, 0 },
		{ CMD_CH_TEMPORAL_ENABLE, 1, 0 },
		{ CMD_CH_STREAMING_MODE, 2, 0 },
		{ CMD_CH_START, 1, 0 },
	};
	static const struct fthd_step looks[] = {
		{ CMD_CH_BRIGHTNESS, 2, 0x80 },
		{ CMD_CH_CONTRAST, 2, 0x80 },
		{ CMD_CH_SATURATION, 2, 0x80 },
		{ CMD_CH_HUE, 2, 0x80 },
		{ CMD_CH_AWB_START, 1, 0 },
	};
	const uint32_t sw = sc->sc_sensor_w, sh = sc->sc_sensor_h, w = sc->sc_width, h = sc->sc_height;
	uint32_t select[2] = { 0, 0 };
	uint32_t output[8] = { 0, w, h, 0, 1 /* YUYV */, w * 2, w, 0x7ff };
	uint32_t crop[5] = { 0 };
	int error;

	/* The largest part in the middle of the sensor with the picture's shape; even, or it faults. */
	if (w * sh >= sw * h) {
		crop[3] = sw & ~1U;
		crop[4] = sw * h / w;
	} else {
		crop[3] = (sh * w / h) & ~1U;
		crop[4] = sh;
	}
	crop[1] = (sw - crop[3]) / 2;
	crop[2] = (sh - crop[4]) / 2;

	error = fthd_cmd(sc, CMD_CH_CAMERA_SELECT, select, sizeof(select), sizeof(select));
	if (error == 0)
		error = fthd_cmd(sc, CMD_CH_CROP_SET, crop, sizeof(crop), sizeof(crop));
	if (error == 0)
		error = fthd_cmd(sc, CMD_CH_OUTPUT_SET, output, sizeof(output), sizeof(output));
	if (error == 0)
		error = fthd_steps(sc, setup, __arraycount(setup), false);
	if (error)
		return error;
	fthd_sleep(200);		/* the exposure settles */
	(void)fthd_steps(sc, looks, __arraycount(looks), true);
	return sc->sc_dead ? EIO : 0;
}

static bool
fthd_buffers_idle(struct fthd_softc *sc)
{
	int i;

	for (i = 0; i < FTHD_NBUF; i++)
		if (sc->sc_buf[i].state != BUF_IDLE)
			return false;
	return true;
}

static void
fthd_stream_stop(struct fthd_softc *sc)
{
	static const struct fthd_step stop[] = {
		{ CMD_CH_STOP, 1, 0 },
		{ CMD_CH_BUFFER_RETURN, 1, 0 },
		{ CMD_CH_FACE_STOP, 1, 0 },
		{ CMD_CH_FACE_DISABLE, 1, 0 },
		{ CMD_CH_TEMPORAL_DISABLE, 1, 0 },
		{ CMD_CH_MOTION_STOP, 1, 0 },
		{ CMD_CH_TEMPORAL_STOP, 1, 0 },
	};
	bool idle = false;
	int i;

	mutex_enter(&sc->sc_ring_lock);
	sc->sc_streaming = false;
	mutex_exit(&sc->sc_ring_lock);
	if (sc->sc_running) {
		(void)fthd_steps(sc, stop, __arraycount(stop), true);
		mutex_enter(&sc->sc_ring_lock);
		for (i = 0; i < 50 && !(idle = fthd_buffers_idle(sc)) && !sc->sc_dead; i++)
			(void)cv_timedwait(&sc->sc_ring_cv, &sc->sc_ring_lock, MAX(mstohz(10), 1));
		mutex_exit(&sc->sc_ring_lock);
		/* It still holds buffers of ours: switch it off before they are freed. */
		if (!idle || sc->sc_dead) {
			aprint_error_dev(sc->sc_dev, "the camera did not stop, switching it off\n");
			fthd_hw_stop(sc);
		} else
			fthd_slots_clear(sc, 0, FTHD_NBUF * FTHD_BUF_SLOTS);
	}
	for (i = 0; i < FTHD_NBUF; i++) {
		if (sc->sc_running && sc->sc_buf[i].desc != 0)
			fthd_mem_free(sc, sc->sc_buf[i].desc);
		fthd_buf_free(sc, &sc->sc_buf[i]);
	}
}

/* ---- video(9) ----------------------------------------------------------------------------------- */

static int
fthd_open(void *arg, int flags)
{
	struct fthd_softc *sc = arg;
	int error = 0;

	mutex_enter(&sc->sc_lock);
	if (!sc->sc_running)
		error = fthd_hw_start(sc);
	mutex_exit(&sc->sc_lock);
	return error;
}

static void
fthd_close(void *arg)
{
	struct fthd_softc *sc = arg;

	mutex_enter(&sc->sc_lock);
	if (sc->sc_running)
		fthd_hw_stop(sc);
	mutex_exit(&sc->sc_lock);
}

static const char *
fthd_get_devname(void *arg)
{
	return "FaceTime HD Camera";
}

static const char *
fthd_get_businfo(void *arg)
{
	return "pci";
}

static void
fthd_fill_format(uint32_t w, uint32_t h, struct video_format *f)
{
	memset(f, 0, sizeof(*f));
	f->pixel_format = VIDEO_FORMAT_YUY2;
	f->width = w;
	f->height = h;
	f->aspect_x = 1;
	f->aspect_y = 1;
	f->stride = w * 2;
	f->sample_size = w * h * 2;
	f->color.primaries = VIDEO_COLOR_PRIMARIES_UNSPECIFIED;
	f->interlace_flags = VIDEO_INTERLACE_OFF;
}

static int
fthd_enum_format(void *arg, uint32_t index, struct video_format *f)
{
	static const uint16_t size[][2] = { { 640, 480 }, { 1280, 720 }, { 640, 360 }, { 320, 240 } };
	struct fthd_softc *sc = arg;
	uint32_t i;

	for (i = 0; i < __arraycount(size); i++) {
		if (size[i][0] > sc->sc_sensor_w || size[i][1] > sc->sc_sensor_h)
			continue;
		if (index-- == 0) {
			fthd_fill_format(size[i][0], size[i][1], f);
			return 0;
		}
	}
	return EINVAL;
}

static int
fthd_get_format(void *arg, struct video_format *f)
{
	struct fthd_softc *sc = arg;

	fthd_fill_format(sc->sc_width, sc->sc_height, f);
	return 0;
}

static int
fthd_try_format(void *arg, struct video_format *f)
{
	struct fthd_softc *sc = arg;

	fthd_fill_format(MIN(MAX(f->width, FTHD_MIN_W), sc->sc_sensor_w) & ~7U,
	    MIN(MAX(f->height, FTHD_MIN_H), sc->sc_sensor_h), f);
	return 0;
}

static int
fthd_set_format(void *arg, struct video_format *f)
{
	struct fthd_softc *sc = arg;
	int error = 0;

	mutex_enter(&sc->sc_lock);
	if (sc->sc_buf[0].data != NULL)
		error = EBUSY;
	else {
		(void)fthd_try_format(sc, f);
		sc->sc_width = f->width;
		sc->sc_height = f->height;
	}
	mutex_exit(&sc->sc_lock);
	return error;
}

/* video(9) does not pass on the rate that was asked for, so there is one. */
static int
fthd_framerate(void *arg, struct video_fract *fract)
{
	fract->numerator = 1;
	fract->denominator = FTHD_FPS;
	return 0;
}

static int
fthd_start_transfer(void *arg)
{
	struct fthd_softc *sc = arg;
	int error = 0, i;

	mutex_enter(&sc->sc_lock);
	if (!sc->sc_running)
		error = EIO;
	for (i = 0; i < FTHD_NBUF && error == 0; i++)
		error = fthd_buf_alloc(sc, i, sc->sc_width * sc->sc_height * 2);
	if (error == 0)
		error = fthd_channel_start(sc);
	if (error == 0) {
		mutex_enter(&sc->sc_ring_lock);
		sc->sc_frameno = 0;
		sc->sc_streaming = true;
		mutex_exit(&sc->sc_ring_lock);
		fthd_queue_buffers(sc);
	} else
		fthd_stream_stop(sc);
	mutex_exit(&sc->sc_lock);
	return error;
}

/* Must not fail: video(4) would then think it still streams. */
static int
fthd_stop_transfer(void *arg)
{
	struct fthd_softc *sc = arg;

	mutex_enter(&sc->sc_lock);
	fthd_stream_stop(sc);
	mutex_exit(&sc->sc_lock);
	return 0;
}

static const struct video_hw_if fthd_hw_if = {
	.open = fthd_open,
	.close = fthd_close,
	.get_devname = fthd_get_devname,
	.get_businfo = fthd_get_businfo,
	.enum_format = fthd_enum_format,
	.get_format = fthd_get_format,
	.set_format = fthd_set_format,
	.try_format = fthd_try_format,
	.start_transfer = fthd_start_transfer,
	.stop_transfer = fthd_stop_transfer,
	.get_framerate = fthd_framerate,
	.set_framerate = fthd_framerate,
};

/* ---- autoconf ----------------------------------------------------------------------------------- */

/* Whoever has the camera open gets no more pictures and has to open it again. */
static bool
fthd_suspend(device_t self, const pmf_qual_t *qual)
{
	fthd_close(device_private(self));
	return true;
}

static bool
fthd_shutdown(device_t self, int how)
{
	return fthd_suspend(self, NULL);
}

static int
fthd_match(device_t parent, cfdata_t cf, void *aux)
{
	const struct pci_attach_args *pa = aux;

	/* Broadcom's number, or Apple's */
	return PCI_PRODUCT(pa->pa_id) == 0x1570 &&
	    (PCI_VENDOR(pa->pa_id) == 0x14e4 || PCI_VENDOR(pa->pa_id) == 0x106b);
}

static int
fthd_map(const struct pci_attach_args *pa, int bar, bus_space_tag_t *t, bus_space_handle_t *h,
    bus_size_t *s)
{
	return pci_mapreg_map(pa, bar, pci_mapreg_type(pa->pa_pc, pa->pa_tag, bar), 0, t, h, NULL, s);
}

/* Also undoes half an attach. */
static int
fthd_detach(device_t self, int flags)
{
	struct fthd_softc *sc = device_private(self);
	int error;

	error = config_detach_children(self, flags);
	if (error)
		return error;
	fthd_close(sc);
	pmf_device_deregister(self);
	if (sc->sc_ih != NULL)
		pci_intr_disestablish(sc->sc_pc, sc->sc_ih);
	if (sc->sc_pihp != NULL)
		pci_intr_release(sc->sc_pc, sc->sc_pihp, 1);
	if (sc->sc_scratch_loaded)
		bus_dmamap_unload(sc->sc_dmat, sc->sc_scratch_map);
	if (sc->sc_scratch_map != NULL)
		bus_dmamap_destroy(sc->sc_dmat, sc->sc_scratch_map);
	if (sc->sc_scratch != NULL)
		kmem_free(sc->sc_scratch, PAGE_SIZE);
	if (sc->sc_isps != 0)
		bus_space_unmap(sc->sc_ispt, sc->sc_isph, sc->sc_isps);
	if (sc->sc_mems != 0)
		bus_space_unmap(sc->sc_memt, sc->sc_memh, sc->sc_mems);
	if (sc->sc_s2s != 0)
		bus_space_unmap(sc->sc_s2t, sc->sc_s2h, sc->sc_s2s);
	cv_destroy(&sc->sc_intr_cv);
	cv_destroy(&sc->sc_ring_cv);
	mutex_destroy(&sc->sc_intr_lock);
	mutex_destroy(&sc->sc_ring_lock);
	mutex_destroy(&sc->sc_lock);
	return 0;
}

static void
fthd_attach(device_t parent, device_t self, void *aux)
{
	struct fthd_softc *sc = device_private(self);
	const struct pci_attach_args *pa = aux;
	char intrbuf[PCI_INTRSTR_LEN];

	sc->sc_dev = self;
	sc->sc_pc = pa->pa_pc;
	sc->sc_tag = pa->pa_tag;
	sc->sc_bus = pa->pa_bus;
	sc->sc_devno = pa->pa_device;
	sc->sc_func = pa->pa_function;
	sc->sc_dmat = pci_dma64_available(pa) ? pa->pa_dmat64 : pa->pa_dmat;
	sc->sc_width = 640;
	sc->sc_height = 480;
	sc->sc_sensor_w = FTHD_MAX_W;
	sc->sc_sensor_h = FTHD_MAX_H;
	TAILQ_INIT(&sc->sc_memlist);
	mutex_init(&sc->sc_lock, MUTEX_DEFAULT, IPL_NONE);
	mutex_init(&sc->sc_ring_lock, MUTEX_DEFAULT, IPL_NONE);
	mutex_init(&sc->sc_intr_lock, MUTEX_DEFAULT, IPL_VM);
	cv_init(&sc->sc_ring_cv, "fthdcmd");
	cv_init(&sc->sc_intr_cv, "fthdintr");

	aprint_naive("\n");
	aprint_normal(": FaceTime HD camera\n");

	if (fthd_map(pa, PCI_BAR(0), &sc->sc_s2t, &sc->sc_s2h, &sc->sc_s2s) != 0 ||
	    fthd_map(pa, PCI_BAR(2), &sc->sc_memt, &sc->sc_memh, &sc->sc_mems) != 0 ||
	    fthd_map(pa, PCI_BAR(4), &sc->sc_ispt, &sc->sc_isph, &sc->sc_isps) != 0) {
		aprint_error_dev(self, "can't map the registers\n");
		return;
	}
	if (sc->sc_s2s < S2_IOMMU(FTHD_NSLOT) || sc->sc_isps < ISP_FW_ARGS + 4 ||
	    sc->sc_mems < FTHD_MEM_MAX) {
		aprint_error_dev(self, "unexpected sizes: %#jx %#jx %#jx\n", (uintmax_t)sc->sc_s2s,
		    (uintmax_t)sc->sc_mems, (uintmax_t)sc->sc_isps);
		return;
	}
	sc->sc_scratch = kmem_zalloc(PAGE_SIZE, KM_SLEEP);
	if (bus_dmamap_create(sc->sc_dmat, PAGE_SIZE, 1, PAGE_SIZE, 0, BUS_DMA_WAITOK,
	    &sc->sc_scratch_map) != 0) {
		sc->sc_scratch_map = NULL;
		aprint_error_dev(self, "can't make a DMA map\n");
		return;
	}
	if (bus_dmamap_load(sc->sc_dmat, sc->sc_scratch_map, sc->sc_scratch, PAGE_SIZE, NULL,
	    BUS_DMA_WAITOK) != 0) {
		aprint_error_dev(self, "can't map a page\n");
		return;
	}
	sc->sc_scratch_loaded = true;

	if (pci_msi_alloc_exact(pa, &sc->sc_pihp, 1) != 0) {
		sc->sc_pihp = NULL;
		aprint_error_dev(self, "no MSI\n");
		return;
	}
	pci_intr_setattr(sc->sc_pc, &sc->sc_pihp[0], PCI_INTR_MPSAFE, true);
	sc->sc_ih = pci_intr_establish_xname(sc->sc_pc, sc->sc_pihp[0], IPL_VM, fthd_intr, sc,
	    device_xname(self));
	if (sc->sc_ih == NULL) {
		aprint_error_dev(self, "can't establish the interrupt\n");
		return;
	}
	aprint_verbose_dev(self, "interrupting at %s\n",
	    pci_intr_string(sc->sc_pc, sc->sc_pihp[0], intrbuf, sizeof(intrbuf)));

	if (!pmf_device_register1(self, fthd_suspend, NULL, fthd_shutdown))
		aprint_error_dev(self, "couldn't establish power handler\n");
	sc->sc_video = video_attach_mi(&fthd_hw_if, self, sc);
}

#ifdef _MODULE
MODULE(MODULE_CLASS_DRIVER, fthd, "pci");

#include "ioconf.c"

static int
fthd_modcmd(modcmd_t cmd, void *arg)
{
	switch (cmd) {
	case MODULE_CMD_INIT:
		return config_init_component(cfdriver_ioconf_fthd, cfattach_ioconf_fthd,
		    cfdata_ioconf_fthd);
	case MODULE_CMD_FINI:
		return config_fini_component(cfdriver_ioconf_fthd, cfattach_ioconf_fthd,
		    cfdata_ioconf_fthd);
	default:
		return ENOTTY;
	}
}
#endif

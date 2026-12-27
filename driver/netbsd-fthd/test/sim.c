/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The driver against a made-up camera: registers that lock at once, and firmware that follows the
 * protocol as the Linux driver describes it, or stops doing so on request. Run by run.sh.
 */
#include "fthd_host.c"

#define R32(p) atomic_load((_Atomic uint32_t *)(void *)(p))
#define W32(p, v) atomic_store((_Atomic uint32_t *)(void *)(p), (v))

atomic_int shim_allocs;
bool shim_quiet = true;
const struct video_hw_if *shim_hw;

static uint8_t *mem;			/* the chip's DRAM */
static _Atomic uint32_t s2[0x4000], isp[0x40000], conf[256];
static int (*intr)(void *);
static void *intr_arg;
static pthread_t fw;
static atomic_bool fw_run;
static uint32_t fwsize;

/* what goes wrong */
static atomic_int hang_op = -1, fail_op = -1, keep_buffers, dead_boot, chatter;
/* what happened */
static atomic_int frames, bad, streaming, mallocs, commands;
static int last_frameno;

enum { C_TERM, C_IO, C_DEBUG, C_H2T, C_T2H, C_MALLOC, C_IOT2H, NCH };
static const struct { const char *name; uint32_t type, source, size; } ch[NCH] = {
	{ "TERMINAL", 2, 0, 8 }, { "IO", 0, 1, 4 }, { "DEBUG", 0, 1, 4 }, { "BUF_H2T", 0, 2, 8 },
	{ "BUF_T2H", 1, 3, 8 }, { "SHAREDMALLOC", 1, 0, 4 }, { "IO_T2H", 1, 1, 4 },
};
static uint32_t ring[NCH], idx[NCH];

#define ISP(r) isp[(r) / 4]
static void fail(const char *what) { printf("  sim: %s\n", what); bad++; }

static void irq(int source)
{
	atomic_fetch_or(&ISP(0x41000), 0x10 << source);
	if (ISP(0x41004) != 0 && conf[0x94 / 4] == 0x200)
		intr(intr_arg);
}

static uint8_t *entry(int c) { return mem + ring[c] + idx[c] * 64; }
static void next(int c) { idx[c] = (idx[c] + 1) % ch[c].size; }

/* A message to the host, when it has answered the one before in this place. */
static bool say(int c, uint32_t addr, uint32_t req, uint32_t resp)
{
	uint8_t *e = entry(c);

	if ((R32(e) & 1) == 0)
		return false;
	W32(e + 4, req);
	W32(e + 8, resp);
	W32(e, addr);
	next(c);
	irq(ch[c].source);
	return true;
}

static uint32_t held[16], nheld, malloced;

/* Into host memory, through the page table, like the chip. */
static void draw(uint32_t slot, uint8_t n)
{
	uint32_t size = ISP(0xf0000) * ISP(0xf0004) * 2, i;

	for (i = 0; i < size; i += 4096)
		memset((void *)((uintptr_t)s2[0x9000 / 4 + slot + i / 4096] << 12), n, MIN(4096, size - i));
}

static void picture(uint32_t list, bool fill)
{
	uint32_t *l = (uint32_t *)(mem + list);
	static uint8_t n;

	if (l[0] != 1 || l[1] != 1 || l[8] != 1 || l[9] != 2 || (l[2] & 0xc0000fff) != 0xc0000000)
		fail("bad buffer descriptor");
	n = n % 255 + 1;
	if (fill)
		draw((l[2] & 0x3fffffff) >> 12, n);
	if (!say(C_T2H, list, 0x180, 0x10000000))
		fail("picture ring full");
}

static uint32_t command(uint32_t at)
{
	uint32_t *m = (uint32_t *)(mem + at), op = m[1] & 0xffff;
	uint8_t *b = (uint8_t *)(m + 2);

	commands++;
	switch (op) {
	case CMD_START:
		strcpy((char *)mem + 0x700000, "hello from the firmware\n");
		say(C_TERM, 0x700000, 24, 0);
		break;
	case CMD_CH_INFO_GET:
		*(uint16_t *)(b + 0x18) = 0x9770;
		b[0x58] = 1;
		break;
	case CMD_CH_CAMERA_CONFIG:
		*(uint16_t *)(b + 8) = 1280;
		*(uint16_t *)(b + 10) = 720;
		break;
	case CMD_CH_SET_FILE_LOAD:
		if (m[4] != 19040 || mem[m[3]] != 0x5a)
			fail("calibration did not arrive");
		break;
	case CMD_CH_CROP_SET:
		if (m[3] + m[5] > 1280 || m[4] + m[6] > 720 || (m[5] & 1))
			fail("bad crop");
		break;
	case CMD_CH_OUTPUT_SET:
		ISP(0xf0000) = m[3];
		ISP(0xf0004) = m[4];
		break;
	case CMD_CH_START:
		streaming = 1;
		say(C_MALLOC, 0, 5000, 'TEST');
		break;
	case CMD_CH_STOP:
		streaming = 0;
		if (malloced != 0) {
			say(C_MALLOC, malloced, 0, 0);
			malloced = 0;
		}
		break;
	case CMD_CH_BUFFER_RETURN:
		while (!keep_buffers && nheld > 0)
			picture(held[--nheld], false);
		break;
	case CMD_POWER_DOWN:
		ISP(0xc3000) = 0x8042006;
		break;
	}
	return op;
}

static void *firmware(void *arg)
{
	uint32_t a, op, midx = 0;
	uint8_t *e;
	int ms;

	for (ms = 0; fw_run; ms++) {
		while (e = entry(C_IO), ((a = R32(e)) & 1) == 0) {
			op = *(uint16_t *)(mem + a + 4);
			if ((int)op == hang_op)
				goto hung;
			command(a);
			*(uint16_t *)(mem + a + 6) = (int)op == fail_op ? 0xbad : 0;
			W32(e, a | 1);
			next(C_IO);
			irq(ch[C_IO].source);
			if (op == CMD_POWER_DOWN)
				return NULL;
		}
		while (e = entry(C_H2T), ((a = R32(e)) & 1) == 0) {
			if (nheld < 16)
				held[nheld++] = a;
			W32(e, a | 1);
			next(C_H2T);
			irq(ch[C_H2T].source);
		}
		/* the answer to our malloc: an address, with our turn in bit 0 */
		e = mem + ring[C_MALLOC] + midx * 64;
		if (midx != idx[C_MALLOC] && (R32(e) & 1)) {
			if ((R32(e) & ~3U) != 0) {
				malloced = R32(e) & ~3U;
				memset(mem + malloced, 0xee, 5000);
				mallocs++;
			}
			midx = (midx + 1) % ch[C_MALLOC].size;
		}
		if (streaming && nheld > 0 && ms % 3 == 0) {
			a = held[0];
			memmove(held, held + 1, --nheld * 4);
			picture(a, true);
			if (chatter)
				say(C_TERM, 0x700000, 24, 0);
		}
		/* gone wrong: stopped, but still writing into the buffers it has */
		if (!streaming && keep_buffers && nheld > 0)
			draw((*(uint32_t *)(mem + held[0] + 8) & 0x3fffffff) >> 12, 1);
		usleep(300);
	}
	return NULL;
hung:
	while (fw_run)
		usleep(300);
	return NULL;
}

static void isp_written(uint32_t r, uint32_t v)
{
	int i, j;

	switch (r) {
	case 0x41024:
		atomic_fetch_and(&ISP(0x41000), ~v);
		break;
	case 0x40004:
		if (v == 0) {
			if (fw_run) {
				fw_run = false;
				pthread_join(fw, NULL);
			}
			ISP(0xe0000) = 0;
			break;
		}
		for (uint32_t k = 0; k < fwsize; k++)
			if (mem[k] != (uint8_t)(k * 7)) {
				fail("firmware did not arrive");
				break;
			}
		for (i = 0; i < FTHD_NSLOT; i++)
			if (s2[0x9000 / 4 + i] == 0) {
				fail("a page table entry leads to page 0");
				break;
			}
		if (dead_boot)
			break;
		ISP(0xc3000) = NCH;
		ISP(0xc3004) = 0x7fff;
		ISP(0xc300c) = 0x100000;
		ISP(0xe0000) = 1;
		atomic_fetch_or(&ISP(0x41000), 0x10);
		break;
	case 0x41020:
		if (ISP(0xe0000) != 1 || v != 0x10)
			break;
		{
			uint32_t q = ISP(0xc3004), at = q + NCH * 256;

			if (q < 0x800000 || ISP(0xc3010) < 0x800000 || *(uint32_t *)(mem + ISP(0xc301c)) != 2)
				fail("bad boot arguments");
			for (i = 0; i < NCH; i++) {
				uint32_t *t = (uint32_t *)(mem + q + i * 256);

				memset(t, 0, 256);
				strcpy((char *)t, ch[i].name);
				t[16] = ch[i].type;
				t[17] = ch[i].source;
				t[18] = ch[i].size;
				t[19] = ring[i] = at;
				idx[i] = 0;
				for (j = 0; j < (int)ch[i].size; j++, at += 64)
					*(uint32_t *)(mem + at) = ch[i].type != 0;
			}
			ISP(0xc3000) = q;
			ISP(0xe0000) = 2;
			atomic_fetch_or(&ISP(0x41000), 0x10);
		}
		break;
	case 0xc300c:
		if (v == 0x8042006 && ISP(0xe0000) == 2) {
			ISP(0xc300c) = 0;
			nheld = malloced = 0;
			streaming = 0;
			fw_run = true;
			pthread_create(&fw, NULL, firmware, NULL);
		}
		break;
	}
}

uint32_t bus_space_read_4(int t, int h, uint32_t r)
{
	KASSERT((r & 3) == 0);
	if (t == 1) {
		KASSERT(r < FTHD_MEM_MAX);
		return R32(mem + r);
	}
	if (t == 2)
		return ISP(r);
	switch (r) {
	case 0x000c: return 1 << 15;
	case 0x2444: return 1 << 13;
	case 0x241c: return 1 << 10;
	case 0x2810: case 0x28b8: return 1;
	case 0x284c: return 3;
	case 0x2018: return 0;
	}
	KASSERT(r / 4 < 0x4000);
	return s2[r / 4];
}

void bus_space_write_4(int t, int h, uint32_t r, uint32_t v)
{
	KASSERT((r & 3) == 0);
	if (t == 1) {
		KASSERT(r < FTHD_MEM_MAX);
		W32(mem + r, v);
	} else if (t == 2) {
		if (r != 0x41000)
			ISP(r) = v;
		isp_written(r, v);
	} else {
		KASSERT(r / 4 < 0x4000);
		if (r >= 0x9000 && r < 0xd000 && v == 0)
			fail("page table entry 0");
		s2[r / 4] = v;
	}
}

uint8_t bus_space_read_1(int t, int h, uint32_t r) { return mem[r]; }
void bus_space_write_1(int t, int h, uint32_t r, uint8_t v) { mem[r] = v; }
pcireg_t pci_conf_read(int pc, int tag, int r) { return conf[r / 4]; }
void pci_conf_write(int pc, int tag, int r, pcireg_t v) { conf[r / 4] = v; }

void *pci_intr_establish_xname(int pc, int ih, int ipl, int (*f)(void *), void *a, const char *n)
{
	intr = f;
	intr_arg = a;
	return a;
}

static bool no_files;
int firmware_open(const char *drv, const char *name, firmware_handle_t *hp)
{
	bool main = strcmp(name, "firmware.bin") == 0;
	size_t i, n = main ? 1417221 : 19040;

	if (no_files || (!main && strcmp(name, "1771_01XX.dat") != 0))
		return ENOENT;
	*hp = malloc(sizeof(**hp));
	(*hp)->n = n;
	(*hp)->d = malloc(n);
	for (i = 0; i < n; i++)
		(*hp)->d[i] = main ? i * 7 : 0x5a;
	if (main)
		fwsize = n;
	return 0;
}

void video_submit_payload(device_t d, const struct video_payload *p)
{
	if (p->size != ISP(0xf0000) * ISP(0xf0004) * 2 || !p->end_of_frame)
		fail("bad payload");
	if (frames > 0 && p->frameno == last_frameno)
		fail("frame number does not toggle");
	last_frameno = p->frameno;
	if (p->data[0] == 0 || p->data[0] != p->data[p->size - 1])
		fail("torn or empty picture");
	frames++;
}

/* ---- the tests ---- */

static int failures;
static struct fthd_softc *sc;
static struct device ppb = { "ppb", NULL, NULL }, pci = { "pci", NULL, &ppb }, dev = { "fthd0", NULL, &pci };
static struct ppb_softc ppbsc;
static int base;

static void check(const char *what, bool ok)
{
	printf("%s %s\n", ok && bad == 0 ? "PASS" : "FAIL", what);
	if (!ok || bad)
		failures++;
	bad = 0;
}

static bool wait_frames(int n)
{
	int i;

	for (i = 0; i < 2000 && frames < n; i++)
		usleep(1000);
	return frames >= n;
}

/* Opens, streams n pictures and closes; false if a step fails, which is still cleaned up. */
static bool use(uint32_t w, uint32_t h, int n)
{
	struct video_format f = { .pixel_format = 99, .width = w, .height = h };
	bool ok = false;

	frames = 0;
	if (shim_hw->open(sc, 0) != 0)
		return false;
	if (shim_hw->set_format(sc, &f) == 0 && f.width == w && f.height == h &&
	    f.sample_size == w * h * 2 && shim_hw->start_transfer(sc) == 0) {
		ok = wait_frames(n);
		if (shim_hw->stop_transfer(sc) != 0)
			ok = false;
	}
	shim_hw->close(sc);
	return ok;
}

/* Nothing left behind, chip off, bus master off. */
static bool clean(void)
{
	return shim_allocs == base && !fw_run && (conf[1] & 4) == 0 && !sc->sc_running &&
	    sc->sc_thread == NULL && TAILQ_EMPTY(&sc->sc_memlist);
}

int main(int argc, char **argv)
{
	static const uint16_t open_ops[] = {
		CMD_START, CMD_PRINT_ENABLE, CMD_CONFIG_GET, CMD_CH_INFO_GET, CMD_CH_CAMERA_CONFIG,
		CMD_CH_SET_FILE_LOAD, CMD_CH_CAMERA_SELECT, CMD_CH_CROP_SET, CMD_CH_AE_SPEED,
		CMD_CH_START, CMD_CH_AWB_START,
	}, stop_ops[] = { CMD_CH_STOP, CMD_CH_BUFFER_RETURN, CMD_CH_TEMPORAL_STOP, CMD_STOP, CMD_POWER_DOWN };
	struct pci_attach_args pa = { .pa_id = 0x157014e4 };
	struct video_format f;
	char what[80];
	bool ok;
	u_int i;

	setvbuf(stdout, NULL, _IOLBF, 0);
	shim_quiet = argc < 2;
	mem = mmap(NULL, FTHD_MEM_MAX, PROT_READ | PROT_WRITE, MAP_ANON | MAP_PRIVATE, -1, 0);
	ppb.priv = &ppbsc;
	dev.priv = sc = calloc(1, sizeof(*sc));
	conf[(0xac + 0x10) / 4] = 0x103;
	check("match", fthd_match(NULL, NULL, &pa) == 1);
	fthd_attach(&pci, &dev, &pa);
	base = shim_allocs;
	check("attach leaves the chip alone", commands == 0 && clean() && shim_hw != NULL);

	check("640x480", use(640, 480, 50) && clean() && mallocs == 1);
	check("link power saving is off", (conf[(0xac + 0x10) / 4] & 0x103) == 0);
	check("1280x720", use(1280, 720, 30) && clean());
	check("320x240", use(320, 240, 30) && clean());
	for (i = 0, ok = true; i < 10; i++)
		ok = ok && use(640, 480, 3) && clean();
	check("ten times in a row", ok);
	ok = shim_hw->open(sc, 0) == 0;
	for (i = 0; i < 5; i++) {
		struct fthd_mem *m;
		u_int n = 0;

		frames = 0;
		ok = ok && shim_hw->start_transfer(sc) == 0 && wait_frames(3) &&
		    shim_hw->stop_transfer(sc) == 0 && sc->sc_running;
		TAILQ_FOREACH(m, &sc->sc_memlist, link)
			n++;
		ok = ok && n == 4;	/* queue, heap, arguments, calibration */
	}
	shim_hw->close(sc);
	check("started and stopped five times while open", ok && clean());
	chatter = 1;
	check("firmware that talks a lot", use(640, 480, 60) && clean());
	chatter = 0;

	for (i = 0; shim_hw->enum_format(sc, i, &f) == 0; i++)
		;
	check("formats", i == 4);
	f.width = 5000;
	f.height = 1;
	shim_hw->try_format(sc, &f);
	check("odd sizes are brought into range", f.width == 1280 && f.height == 240);

	no_files = true;
	check("no firmware file", !use(640, 480, 1) && clean());
	no_files = false;
	dead_boot = 1;
	check("firmware that never starts", !use(640, 480, 1) && clean());
	dead_boot = 0;
	for (i = 0; i < __arraycount(open_ops); i++) {
		snprintf(what, sizeof(what), "hangs at command %#x, works the next time", open_ops[i]);
		hang_op = open_ops[i];
		ok = !use(640, 480, 1) && clean();
		hang_op = -1;
		check(what, ok && use(640, 480, 3) && clean());
	}
	for (i = 0; i < __arraycount(stop_ops); i++) {
		snprintf(what, sizeof(what), "hangs at command %#x while stopping", stop_ops[i]);
		hang_op = stop_ops[i];
		ok = use(640, 480, 3) && clean();
		hang_op = -1;
		check(what, ok && use(640, 480, 3) && clean());
	}
	fail_op = CMD_CH_CROP_SET;
	check("refuses a command", !use(640, 480, 1) && clean());
	fail_op = CMD_CH_HUE;
	check("refuses a colour setting, which does not matter", use(640, 480, 3) && clean());
	fail_op = -1;
	keep_buffers = 1;
	check("never gives the buffers back", use(640, 480, 3) && clean());
	keep_buffers = 0;

	frames = 0;
	ok = shim_hw->open(sc, 0) == 0 && shim_hw->start_transfer(sc) == 0 && wait_frames(5);
	fthd_suspend(&dev, NULL);
	ok = ok && !fw_run && (conf[1] & 4) == 0;
	shim_hw->stop_transfer(sc);
	shim_hw->close(sc);
	check("sleep in the middle of a stream", ok && clean() && use(640, 480, 3) && clean());

	fthd_detach(&dev, 0);
	check("detach frees everything", shim_allocs == 0);
	free(sc);
	printf(failures ? "%d FAILED\n" : "ALL PASSED\n", failures);
	return failures != 0;
}

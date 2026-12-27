/*
 * Drives the AC-PHY driver through its PHY operations against chip.c and writes the register
 * trace. Usage: scen TABLES-FILE > trace
 */
#include "b43.h"
#include "phy_ac.h"
#include "phy_common.h"
#include "bwn_b43_priv.h"
#include "chip.h"

extern const struct b43_phy_operations b43_phyops_ac;
extern int bwn_ac_elna_gain, bwn_ac_txiq5g_a;
void bwn_b43_txiq5g(struct bwn_b43 *, int);
void bwn_b43_crs_apply(struct bwn_b43 *, uint8_t);
void bwn_b43_set_txidx(struct bwn_b43 *, int);
void bwn_b43_pwrdbg(struct bwn_b43 *);
int bwn_txpwr_loop;

/* ---- what the AC-PHY code links against ---- */
static int verbose;
#define LOGFN(n) void n(struct b43_wl *wl, const char *fmt, ...) { va_list ap; (void)wl; \
	if (!verbose) return; va_start(ap, fmt); fprintf(stderr, #n ": "); vfprintf(stderr, fmt, ap); va_end(ap); }
LOGFN(b43info) LOGFN(b43err) LOGFN(b43warn) LOGFN(b43dbg)

u16 b43_radio_read(struct b43_wldev *d, u16 r) { return d->phy.ops->radio_read(d, r); }
void b43_radio_write(struct b43_wldev *d, u16 r, u16 v) { d->phy.ops->radio_write(d, r, v); }
void b43_radio_mask(struct b43_wldev *d, u16 r, u16 m) { b43_radio_write(d, r, b43_radio_read(d, r) & m); }
void b43_radio_set(struct b43_wldev *d, u16 r, u16 s) { b43_radio_write(d, r, b43_radio_read(d, r) | s); }
void b43_radio_maskset(struct b43_wldev *d, u16 r, u16 m, u16 s) { b43_radio_write(d, r, (b43_radio_read(d, r) & m) | s); }
bool b43_radio_wait_value(struct b43_wldev *d, u16 r, u16 m, u16 v, int delay, int timeout)
{
	for (int i = 0; i < timeout; i += delay) {
		if ((b43_radio_read(d, r) & m) == v) return true;
		udelay(delay);
	}
	return false;
}
u16 b43_phy_read(struct b43_wldev *d, u16 r) { b43_write16f(d, B43_MMIO_PHY_CONTROL, r); return b43_read16(d, B43_MMIO_PHY_DATA); }
void b43_phy_write(struct b43_wldev *d, u16 r, u16 v) { b43_write16f(d, B43_MMIO_PHY_CONTROL, r); b43_write16(d, B43_MMIO_PHY_DATA, v); }
void b43_phy_copy(struct b43_wldev *d, u16 t, u16 s) { b43_phy_write(d, t, b43_phy_read(d, s)); }
void b43_phy_mask(struct b43_wldev *d, u16 r, u16 m) { d->phy.ops->phy_maskset(d, r, m, 0); }
void b43_phy_set(struct b43_wldev *d, u16 r, u16 s) { d->phy.ops->phy_maskset(d, r, 0xffff, s); }
void b43_phy_maskset(struct b43_wldev *d, u16 r, u16 m, u16 s) { d->phy.ops->phy_maskset(d, r, m, s); }
static int suspended;
void b43_mac_suspend(struct b43_wldev *d) { (void)d; suspended++; }
void b43_mac_enable(struct b43_wldev *d) { (void)d; if (--suspended < 0) panic("MAC enable without suspend\n"); }
static struct bcma_device d11, ccore;
u32 bcma_read32(struct bcma_device *c, u16 o) { KASSERT(c == &ccore); return chip_backplane_read(0, o); }
void bcma_write32(struct bcma_device *c, u16 o, u32 v) { KASSERT(c == &ccore); chip_backplane_write(0, o, v); }
u32 bcma_aread32(struct bcma_device *c, u16 o) { KASSERT(c == &d11); return chip_backplane_read(1, o); }
void bcma_awrite32(struct bcma_device *c, u16 o, u32 v) { KASSERT(c == &d11); chip_backplane_write(1, o, v); }
u32 bcma_chipco_gpio_control(struct bcma_drv_cc *cc, u32 m, u32 v) { (void)cc; chip_gpio_control(m, v); return 0; }

/* ---- scenarios ---- */
static struct bwn_b43 b;
static struct bcma_bus bus;
static struct ssb_sprom sprom;
static const void *tables; static size_t tables_len;

static void band(int ch) { b.chan.band = ch <= 14 ? NL80211_BAND_2GHZ : NL80211_BAND_5GHZ; }

static void setup(int radio_rev, int board_type)
{
	memset(&b, 0, sizeof(b)); memset(&bus, 0, sizeof(bus));
	b.dev.dev = &b.busdev; b.dev.wl = &b.wl; b.wl.hw = &b.hw; b.wl.current_dev = &b.dev;
	b.hw.conf.chandef.chan = &b.chan;
	b.busdev.read16 = chip_read16; b.busdev.write16 = chip_write16;
	b.busdev.read32 = chip_read32; b.busdev.write32 = chip_write32;
	b.busdev.bdev = &d11; d11.bus = &bus; bus.drv_cc.core = &ccore; bus.drv_cc.pmu.core = &ccore;
	b.busdev.bus_sprom = &sprom; b.busdev.core_rev = 42; b.busdev.board_type = board_type;
	b.busdev.board_vendor = 0x106b; b.busdev.chip_id = 0x4360;
	b.dev.phy.ops = &b43_phyops_ac; b.dev.phy.type = B43_PHYTYPE_AC; b.dev.phy.rev = 1;
	b.dev.phy.radio_ver = 0x2069; b.dev.phy.radio_rev = radio_rev;
	band(11);
}

static int tune(int primary, int bw, int sb)
{
	char s[80];
	int center = primary, err;
	u16 cs;

	if (bw == 1) center = sb ? primary - 2 : primary + 2;
	if (bw == 2) center = primary + 6 - 4 * sb;
	cs = center | (bw == 2 ? B43_CHSPEC_BW_80 : bw == 1 ? B43_CHSPEC_BW_40 : B43_CHSPEC_BW_20) |
	    (bw ? sb << 8 : 0) | (primary > 14 ? B43_CHSPEC_5G : 0);
	snprintf(s, sizeof(s), "tune channel %d, %d MHz, center %d, sideband %d", primary, 20 << bw, center, sb);
	chip_note(s);
	band(primary);
	b.dev.phy.chanspec = cs;
	err = b.dev.phy.ops->switch_channel(&b.dev, primary);
	chip_flush();
	printf("= switch_channel %d chan %d chanspec %04x\n", err, b.dev.phy.channel, b.dev.phy.chanspec);
	return err;
}

static int up(bool first)
{
	const struct b43_phy_operations *o = b.dev.phy.ops;
	int err;

	chip_note(first ? "bring-up" : "bring-up again");
	band(11);
	if (first) { err = o->allocate(&b.dev); printf("= allocate %d\n", err); }
	err = b43_ac_tables_load(&b.dev, tables, tables_len);
	if (err) panic("tables: %d\n", err);
	o->prepare_structs(&b.dev);
	b.dev.phy.channel = o->get_default_chan(&b.dev);
	if (o->switch_analog) o->switch_analog(&b.dev, true);
	chip_note("radio on");
	o->software_rfkill(&b.dev, false);
	chip_note("PHY init");
	err = o->init(&b.dev);
	chip_flush();
	printf("= init %d default channel %d\n", err, b.dev.phy.channel);
	return err;
}

static void down(void) { chip_note("radio off"); b.dev.phy.ops->software_rfkill(&b.dev, true); }
static void done(void)
{
	KASSERT(suspended == 0);
	chip_flush();
	printf("= state %016llx usec %lu\n", (unsigned long long)chip_hash(), chip.usec);
	b.dev.phy.ops->free(&b.dev);
}

static void board(int kind)
{
	memset(&sprom, 0, sizeof(sprom));
	if (kind == 0) return;			/* no usable SROM */
	sprom.revision = 11; sprom.rxchain = sprom.txchain = kind == 2 ? 7 : 3;
	sprom.boardflags = kind == 2 ? 0x10001001 : kind == 3 ? 0x1000 : 0x10000000;
	sprom.femctrl = 2; sprom.boardflags3 = kind == 3 ? 2 : 1; sprom.fem.ghz2.tssipos = kind & 3;
	for (int c = 0; c < 3; c++) {
		sprom.rxcal2g[c] = 0x21 + c * 9; sprom.rxcal5gl[c] = 0x1a + c * 11;
		sprom.rxcal5gm[c] = 0x33; sprom.rxcal5gh[c] = kind == 2 ? 0x2c + c : c == 1 ? 0xff : 0;
		sprom.core_pwr_info[c].maxpwr_2g = kind == 3 ? 0xfe + c : 0x48 + 2 * c;
		sprom.core_pwr_info[c].pa_2g[0] = kind == 3 && c == 1 ? 0 : kind == 3 && c == 2 ? 0x8000 : (u16)(-170 - c * 5);
		sprom.core_pwr_info[c].pa_2g[1] = 4700 + c * 60;
		sprom.core_pwr_info[c].pa_2g[2] = (u16)(-620 + c * 11);
	}
}

static void walk(void)
{
	static const u8 ch5[] = { 36, 40, 44, 48, 52, 56, 60, 64, 100, 104, 108, 112, 116, 120, 124, 128, 132,
		136, 140, 144, 149, 153, 157, 161, 165 };
	static const u8 c80[] = { 42, 58, 106, 122, 138, 155 };
	int i, j;

	for (i = 1; i <= 14; i++) tune(i, 0, 0);
	for (i = 0; i < (int)sizeof(ch5); i++) tune(ch5[i], 0, 0);
	tune(6, 0, 0);
	for (i = 0; i + 1 < (int)sizeof(ch5); i += 2) { tune(ch5[i], 1, 0); tune(ch5[i + 1], 1, 1); }
	for (i = 0; i < 6; i++) for (j = 0; j < 4; j++) tune(c80[i] - 6 + 4 * j, 2, j);
	tune(1, 0, 0); tune(36, 2, 0); tune(36, 1, 0); tune(36, 0, 0); tune(36, 0, 0);
	tune(0, 0, 0); tune(20, 0, 0); tune(167, 0, 0); tune(165, 2, 3);
}

static void knobs(void)
{
	chip_note("TX power index 60"); bwn_b43_set_txidx(&b, 60);
	tune(44, 2, 2);
	chip_note("TX power index default"); bwn_b43_set_txidx(&b, 0);
	chip_note("5 GHz TX IQ 37"); bwn_b43_txiq5g(&b, 37);
	tune(3, 0, 0);
	chip_note("5 GHz TX IQ -160"); bwn_b43_txiq5g(&b, -160);
	chip_note("forced CRS threshold 70"); bwn_b43_crs_apply(&b, 70);
	bwn_b43_crs_apply(&b, 0);
	chip_note("power state dump"); bwn_b43_pwrdbg(&b);
}

int main(int argc, char **argv)
{
	static const struct { int rrev, btype, board; unsigned faults, accmask; int loop, elna, full; uint32_t seed; } S[] = {
		{ 4, 0x117, 1, 0, 0x003f, 0, 11, 1, 1 },	/* the common board, every channel */
		{ 4, 0x134, 2, 0, 0x01ff, 1, 11, 1, 2 },	/* three chains, both eLNAs, power loop on */
		{ 3, 0x137, 3, 0, 0x0007, 0, 11, 1, 3 },	/* older radio, odd SROM values */
		{ 8, 0x100, 0, 0, 0x0fff, 1, 0, 0, 4 },		/* no SROM */
		{ 4, 0x117, 0, 0, 0x0000, 0, 11, 0, 5 },
		{ 4, 0x117, 1, FAULT_IQEST | FAULT_RFSEQ, 0x3f, 0, 11, 0, 6 },
		{ 4, 0x117, 1, FAULT_RCAL | FAULT_VCO, 0x3f, 0, 11, 0, 7 },
		{ 4, 0x117, 1, FAULT_RCCAL | FAULT_AFE, 0x3f, 0, 11, 0, 8 },
		{ 5, 0x117, 1, 0, 0x3f, 0, 11, 0, 9 },		/* unsupported radio */
	};

	if (getenv("V")) verbose = 1;
	if (argc > 1) {
		static u8 buf[1 << 20];
		FILE *f = fopen(argv[1], "rb");

		if (!f) { perror(argv[1]); return 1; }
		tables_len = fread(buf, 1, sizeof(buf), f); tables = buf; fclose(f);
	}
	for (unsigned i = 0; i < sizeof(S) / sizeof(S[0]); i++) {
		printf("## scenario %u: radio rev %d, board %d type %x, faults %x\n", i, S[i].rrev, S[i].board, S[i].btype, S[i].faults);
		chip_reset(stdout, S[i].seed * 7919, S[i].faults);
		chip.accmask = S[i].accmask;
		bwn_txpwr_loop = S[i].loop; bwn_ac_elna_gain = S[i].elna; bwn_ac_txiq5g_a = -160;
		board(S[i].board); setup(S[i].rrev, S[i].btype);
		if (up(true) == 0) {
			if (S[i].full) walk();
			tune(6, 0, 0); tune(149, 2, 0); tune(149, 2, 0); knobs();
			down(); up(false); tune(40, 1, 1);
			bwn_b43_set_txidx(&b, 0);
			down(); down(); b.dev.phy.ops->software_rfkill(&b.dev, false);
		}
		done();
	}
	return 0;
}

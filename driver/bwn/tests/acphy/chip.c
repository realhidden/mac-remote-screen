/*
 * A register-level model of an AC-PHY chip for trace tests: PHY, radio and table memory behind
 * the 802.11 core's MMIO windows, pre-filled with junk so a read-modify-write that drops or
 * keeps the wrong bits shows, plus the self-clearing and done bits the driver polls.
 * Writes are logged in order (see ev() for what is left out):
 *   P reg val       PHY register            R reg val     radio register
 *   T id off val    table entry (as committed through the data ports)
 *   M off val       other MMIO              A off val     agent register    C off val  ChipCommon
 *   G mask val      GPIO control
 * Delays are summed and printed with the next write as "+usec".
 */
#include "hostkern.h"
#include "chip.h"

struct chip chip;
static FILE *out;
static unsigned long delay_acc;

static uint32_t mix(uint32_t x)
{
	x ^= x >> 16; x *= 0x7feb352d; x ^= x >> 15; x *= 0x846ca68b; x ^= x >> 16;
	return x;
}

void host_delay(unsigned long us) { delay_acc += us; chip.usec += us; }

/*
 * The log keeps what the hardware can notice: a write that does not change the register is
 * dropped, and consecutive writes to one register with no delay between them are merged into
 * the last value, unless that would hide a pulse. RAW=1 in the environment logs every write.
 */
static struct { bool on; char k; unsigned a; uint64_t before, now; char txt[40]; unsigned long delay; } pend;
static int raw = -1;

static void flush(void)
{
	if (!pend.on) return;
	pend.on = false;
	fprintf(out, "%c %03x %s", pend.k, pend.a, pend.txt);
	if (pend.delay) fprintf(out, " +%lu", pend.delay);
	fputc('\n', out);
}

static void ev(char k, unsigned a, uint64_t before, uint64_t now, bool trigger, const char *txt)
{
	if (raw < 0) raw = getenv("RAW") != NULL;
	if (!raw && before == now && !trigger) return;
	if (!raw && pend.on && k != 'T' && pend.k == k && pend.a == a && !delay_acc && now != pend.before && !trigger) {
		pend.now = now;
		snprintf(pend.txt, sizeof(pend.txt), "%s", txt);
		return;
	}
	flush();
	pend.on = true; pend.k = k; pend.a = a; pend.before = before; pend.now = now; pend.delay = delay_acc;
	snprintf(pend.txt, sizeof(pend.txt), "%s", txt);
	delay_acc = 0;
}

void chip_note(const char *s)
{
	flush();
	if (chip.seed) fprintf(out, "= state %016llx\n", (unsigned long long)chip_hash());
	delay_acc = 0;
	fprintf(out, "# %s\n", s);
}

void chip_flush(void) { flush(); }

void chip_reset(FILE *f, uint32_t seed, unsigned faults)
{
	unsigned i, j;

	out = f;
	memset(&chip, 0, sizeof(chip));
	chip.seed = seed;
	chip.faults = faults;
	for (i = 0; i < 0x2000; i++) chip.phy[i] = mix(seed ^ (0x10000 + i));
	for (i = 0; i < 0x1000; i++) chip.radio[i] = mix(seed ^ (0x20000 + i));
	for (i = 0; i < 0x1000; i++) chip.mmio[i] = mix(seed ^ (0x30000 + i));
	for (i = 0; i < 256; i++)
		for (j = 0; j < 1024; j++)
			chip.tbl[i][j] = ((uint64_t)mix(seed ^ (0x100000 + i * 1024 + j)) << 16 |
			    (mix(seed ^ (0x900000 + i * 1024 + j)) & 0xffff));
	/* the two RX filter stages' gain (dB) and code tables have usable power-on contents */
	for (i = 68; i < 160; i += 32)
		for (j = 0; j < 8; j++) {
			chip.tbl[i][96 + j] = chip.tbl[i][112 + j] = seed % 3 == 2 ? 16 * j / 3 : (3 + seed % 3) * j;
			chip.tbl[i + 1][96 + j] = chip.tbl[i + 1][112 + j] = j;
		}
	delay_acc = 0;
}

static uint32_t meas(uint32_t what)	/* the n-th reading of a measured quantity */
{
	return mix(chip.seed ^ 0x5a5a0000 ^ what * 0x101 ^ chip.nmeas[what & 0xfff]++);
}

static uint16_t phy_read(uint16_t r)
{
	uint64_t e;

	switch (r) {
	case 0x00f:	/* table data, low word; the offset advances */
		e = chip.tbl[chip.tid & 0xff][chip.toff++ & 1023];
		return e & 0xffff;
	case 0x010:
		return chip.tbl[chip.tid & 0xff][chip.toff & 1023] >> 16;
	case 0x011:
		e = chip.tbl[chip.tid & 0xff][chip.toff & 1023] >> (16 * chip.wide);
		if (++chip.wide == 3) { chip.wide = 0; chip.toff++; }
		return e & 0xffff;
	case 0x270:	/* IQ estimator command: bit 0 clears when the run ends */
		if (!(chip.faults & FAULT_IQEST) && chip.usec - chip.t_iq >= 35) chip.phy[r] &= ~1;
		return chip.phy[r];
	case 0x403:	/* RF sequencer status: the triggered bits stay up for a while */
		if (!(chip.faults & FAULT_RFSEQ) && chip.usec - chip.t_seq >= 25) chip.rfseq = 0;
		return chip.rfseq;
	}
	switch (r & 0x1ff) {	/* estimator accumulators of core 0/1/2 at 0x6c0/0x8c0/0xac0 */
	case 0x0c1: case 0x0c3: case 0x0c5:
		if (r >= 0x6c0 && r < 0xb00) return meas(r) & chip.accmask;
		break;
	case 0x0c0: case 0x0c2: case 0x0c4:
		if (r >= 0x6c0 && r < 0xb00) return meas(r);
		break;
	case 0x040:	/* TX power control status */
		if (r >= 0x640 && r < 0xb00) return meas(r);
		break;
	}
	return chip.phy[r & 0x1fff];
}

static void tbl_commit(uint64_t v, const char *fmt, ...)
{
	char b[64];
	va_list ap;

	va_start(ap, fmt);
	vsnprintf(b, sizeof(b), fmt, ap);
	va_end(ap);
	{
		uint64_t old = chip.tbl[chip.tid & 0xff][chip.toff & 1023];
		char l[40];

		snprintf(l, sizeof(l), "%03x %s", chip.toff, b);
		chip.tbl[chip.tid & 0xff][chip.toff & 1023] = v;
		ev('T', chip.tid, old, v, false, l);
	}
	chip.toff++;
	chip.hi_valid = false;
}

static void phy_write(uint16_t r, uint16_t v)
{
	char b[16];
	uint64_t e;
	uint16_t old;

	if (r >= 0x2000) panic("PHY register %x\n", r);
	switch (r) {
	case 0x00d: chip.tid = v; chip.wide = 0; chip.hi_valid = false; return;
	case 0x00e: chip.toff = v; chip.wide = 0; chip.hi_valid = false; return;
	case 0x010: chip.hi = v; chip.hi_valid = true; return;
	case 0x00f:
		if (chip.hi_valid) tbl_commit((uint64_t)chip.hi << 16 | v, "%04x%04x", chip.hi, v);
		else {
			e = chip.tbl[chip.tid & 0xff][chip.toff & 1023];
			tbl_commit((e & ~(uint64_t)0xffff) | v, "%04x", v);
		}
		return;
	case 0x011:
		chip.w[chip.wide++] = v;
		if (chip.wide == 3) {
			chip.wide = 0;
			tbl_commit((uint64_t)chip.w[2] << 32 | (uint64_t)chip.w[1] << 16 | chip.w[0],
			    "%04x:%04x:%04x", chip.w[0], chip.w[1], chip.w[2]);
		}
		return;
	case 0x402: chip.rfseq = v & ~chip.phy[r] ? v & ~chip.phy[r] : v; chip.t_seq = chip.usec; break;
	case 0x270: if (v & 1) chip.t_iq = chip.usec; break;
	}
	old = chip.phy[r];
	/* 0x1000-0x1fff are broadcast windows onto the three per-core banks */
	if (r >= 0x1600 && r < 0x1800) {
		if (chip.phy[r - 0x1000] != v || chip.phy[r - 0xe00] != v || chip.phy[r - 0xc00] != v) old = ~v;
		chip.phy[r - 0x1000] = chip.phy[r - 0xe00] = chip.phy[r - 0xc00] = v;
	}
	chip.phy[r] = v;
	snprintf(b, sizeof(b), "%04x", v);
	ev('P', r, old, v, r == 0x402 || (r == 0x270 && (v & 1)), b);
}

static uint16_t radio_read(uint16_t r)
{
	uint16_t v = chip.radio[r & 0xfff];

	switch (r) {
	case 0x40b:	/* R calibration: valid in bit 3, value in 4-8 */
		return (v & ~0x1f8) | (!(chip.faults & FAULT_RCAL) && (v & 1) && chip.usec - chip.t_r >= 25 ? 8 : 0) |
		    (meas(0x40b) & 0x1f) << 4;
	case 0x413:	/* RC calibration done: bit 4 */
		return (v & ~0x10) | (!(chip.faults & FAULT_RCCAL) && (chip.radio[0x411] & 1) && chip.usec - chip.t_rc >= 350 ? 0x10 : 0);
	case 0x414: return 0x100 + (meas(0x414) & 0x3f);
	case 0x415: return 0x180 + (meas(0x415) & 0x7f);
	case 0x416: return meas(0x416);
	case 0x90b:	/* VCO calibration done: bit 8 */
		return (v & ~0x100) | (!(chip.faults & FAULT_VCO) && (chip.radio[0x8dc] & 0x2000) && chip.usec - chip.t_vco >= 45 ? 0x100 : 0);
	case 0x144: case 0x344: case 0x544:	/* ADC calibration state: bits 0 and 1 */
		return (v & ~3) | (chip.faults & FAULT_AFE ? 1 : chip.usec - chip.t_adc[r >> 9] >= 35 ? 3 : 0);
	}
	return v;
}

uint16_t chip_read16(struct b43_bus_dev *d, uint16_t o)
{
	(void)d;
	switch (o) {
	case 0x3e0: return 0x1b01;
	case 0x3fe: return phy_read(chip.psel);
	case 0x3da: return radio_read(chip.rsel);
	}
	return chip.mmio[o & 0xfff];
}

void chip_write16(struct b43_bus_dev *d, uint16_t o, uint16_t v)
{
	char b[16];

	(void)d;
	snprintf(b, sizeof(b), "%04x", v);
	switch (o) {
	case 0x3fc: chip.psel = v; return;
	case 0x3fe: phy_write(chip.psel, v); return;
	case 0x3d8: chip.rsel = v; return;
	case 0x3da:
		if (chip.rsel >= 0x1000) panic("radio register %x\n", chip.rsel);
		ev('R', chip.rsel, chip.radio[chip.rsel], v, false, b);
		switch (chip.rsel) {
		case 0x40b: if (v & ~chip.radio[0x40b] & 1) chip.t_r = chip.usec; break;
		case 0x411: if (v & ~chip.radio[0x411] & 1) chip.t_rc = chip.usec; break;
		case 0x8dc: if (v & ~chip.radio[0x8dc] & 0x2000) chip.t_vco = chip.usec; break;
		case 0x122: case 0x322: case 0x522: if ((v & 0xf) == 0xf) chip.t_adc[chip.rsel >> 9] = chip.usec; break;
		}
		chip.radio[chip.rsel] = v;
		return;
	}
	ev('M', o, chip.mmio[o & 0xfff], v, false, b);
	chip.mmio[o & 0xfff] = v;
}

uint32_t chip_read32(struct b43_bus_dev *d, uint16_t o)
{
	(void)d;
	return chip.mmio[o & 0xfff] | (uint32_t)chip.mmio[(o + 2) & 0xfff] << 16;
}

void chip_write32(struct b43_bus_dev *d, uint16_t o, uint32_t v)
{
	char b[16];

	(void)d;
	chip.mmio[o & 0xfff] = v; chip.mmio[(o + 2) & 0xfff] = v >> 16;
	snprintf(b, sizeof(b), "%08x", v);
	ev('M', o, ~(uint64_t)0, v, true, b);
}

uint32_t chip_backplane_read(int agent, uint16_t o) { return (agent ? chip.agent : chip.cc)[o & 0xfff]; }
void chip_backplane_write(int agent, uint16_t o, uint32_t v)
{
	char b[16];

	uint32_t *m = &(agent ? chip.agent : chip.cc)[o & 0xfff];

	snprintf(b, sizeof(b), "%08x", v);
	ev(agent ? 'A' : 'C', o, *m, v, false, b);
	*m = v;
}

void chip_gpio_control(uint32_t mask, uint32_t val)
{
	char b[16];

	snprintf(b, sizeof(b), "%x", val);
	ev('G', mask, 0, 0, true, b);
}

/* the memory the scenario left behind, so differently ordered but equivalent code can be told apart */
uint64_t chip_hash(void)
{
	uint64_t h = 1469598103934665603ULL;
	size_t i;
#define H(a) for (i = 0; i < sizeof(a); i++) { h ^= ((const uint8_t *)(a))[i]; h *= 1099511628211ULL; }
	H(chip.phy) H(chip.radio) H(chip.tbl) H(chip.agent) H(chip.cc)
	return h;
}

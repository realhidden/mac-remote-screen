/*	$Id$	*/

/*-
 * Copyright (c) 2026 Zsombor Paroczi
 * All rights reserved.
 *
 * Redistribution and use in source and binary forms, with or without
 * modification, are permitted provided that the following conditions
 * are met:
 *
 * 1. Redistributions of source code must retain the above copyright
 *    notice, this list of conditions and the following disclaimer.
 * 2. Redistributions in binary form must reproduce the above copyright
 *    notice, this list of conditions and the following disclaimer in
 *    the documentation and/or other materials provided with the
 *    distribution.
 *
 * THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
 * ``AS IS'' AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
 * LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS
 * FOR A PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE
 * COPYRIGHT HOLDERS OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT,
 * INCIDENTAL, SPECIAL, EXEMPLARY OR CONSEQUENTIAL DAMAGES (INCLUDING,
 * BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES;
 * LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED
 * AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY,
 * OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT
 * OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
 * SUCH DAMAGE.
 */

/*
 * Smart battery (SBS) behind an EC-embedded SMBus host, attached at the
 * firmware's ACPI0002 "Smart Battery Subsystem" node.  Written for the
 * MacBookAir7,2, whose battery Apple exposes twice in the DSDT:
 *
 *   \_SB.BAT0   (PNP0C0A) - control-method battery; _STA/_BST/_BIF AML that
 *               walks the EC SMBus host with a mutex and Sleep loops.  NetBSD's
 *               acpibat(4) panics on this path (use-after-free in
 *               AcpiPsCompleteOp via acpibat_update_status, 2026-10-20), so it
 *               is configured out of this kernel.
 *   \_SB.PCI0.LPCB.EC.SMB0.SBS0 (ACPI0002) - this driver's node.  SMB0 is the
 *               SMBus 1.0 host controller inside the EC (ACPI0001, _EC 0x2010);
 *               its registers are EC memory at 0x20-0x31.
 *
 * This driver reads the same SBS registers over the same EC SMBus host as the
 * AML would, but from C, one word at a time, exactly as the firmware's own
 * SMB0.SBRW method does: wait SPTR idle, write address<<1 to SADR, the SBS
 * register to SCMD, 0x09 (read word) to SPTR, poll SPTR back to idle, take
 * the word from EC 0x24; SSTS & 0x1f is the error status.
 *
 * Register map and semantics taken from the Air's DSDT:
 *   EC 0x20 SPTR, 0x21 SSTS, 0x22 SADR, 0x23 SCMD, 0x24 word/block data
 *   battery at SMBus 0x0b (voltage 0x09, current 0x0a, relative charge 0x0d,
 *   capacity words 0x0f/0x10, charge gate 0x16, design capacity 0x18)
 *   battery selector at SMBus 0x0a register 0x01: bit 0 = battery present
 *   EC 0x60 bit 1 (EACP) = AC adapter connected
 * Capacity is derived (see SBS_DESIGNCAPACITY notes); current is a signed mA
 * word; charging is AC present and gate 0x16 bit 0x40 clear, which is how the
 * firmware's own UBST decides it.
 */

#include <sys/cdefs.h>
__KERNEL_RCSID(0, "$Id$");

#include <sys/param.h>
#include <sys/systm.h>
#include <sys/device.h>
#include <sys/kernel.h>
#include <sys/module.h>
#include <sys/pmf.h>
#include <sys/rwlock.h>
#include <sys/sysctl.h>
#include <sys/time.h>
#include <sys/cpu.h>
#include <sys/xcall.h>

#include <machine/cpufunc.h>

#include <dev/acpi/acpireg.h>
#include <dev/acpi/acpivar.h>
#include <dev/acpi/acpi_ecvar.h>

#include <dev/sysmon/sysmonvar.h>

/* EC-embedded SMBus host registers (EC memory offsets). */
#define ECSMB_PTR	0x20	/* protocol: 0 idle, 0x09 read word */
#define ECSMB_STS	0x21	/* status, & 0x1f = error */
#define ECSMB_ADR	0x22	/* slave address << 1 */
#define ECSMB_CMD	0x23	/* SBS register */
#define ECSMB_DATA	0x24	/* word data, low byte first */

#define ECSMB_READ_WORD	0x09

/* Poll like the AML does (SBPC waits up to 1000 x Sleep(1)); never block. */
#define ECSMB_IDLE_TRIES	100
#define ECSMB_XACT_TRIES	100

/* SMBus slave addresses on this bus. */
#define SBS_BATTERY	0x0b
#define SBS_SELECTOR	0x0a

/* SBS registers (word reads). */
#define SBS_SELECTOR_STATUS	0x01
#define SBS_TEMPERATURE		0x08	/* 0.1 K */
#define SBS_VOLTAGE		0x09
#define SBS_CURRENT		0x0a
#define SBS_AVGCURRENT		0x0b	/* one-minute rolling average, mA */
#define SBS_RELCHARGE		0x0d
#define SBS_CHARGE		0x0f
#define SBS_FULLCHARGE		0x10
#define SBS_AVGTIMETOEMPTY	0x12	/* minutes, 0xffff = not discharging */
#define SBS_AVGTIMETOFULL	0x13	/* minutes, 0xffff = not charging */
#define SBS_MODE_AND_GATE	0x16
#define SBS_CYCLECOUNT		0x17
#define SBS_DESIGNCAPACITY	0x18
#define SBS_DESIGNVOLTAGE	0x19	/* mV */

/*
 * Measured on the Air's battery (live word reads): registers sit at their
 * standard SBS slots and 0x03/0x08/0x09/0x0d are real, but 0x0f (remaining
 * capacity) and 0x10 (full-charge capacity) return hard zero, while 0x18
 * returns 7150 - the design capacity in mAh (7150 mAh * 7.6 V = 54.3 Wh,
 * Apple's spec for this pack).  0x16 returns 0x42c0, which is not a capacity;
 * the firmware's UBST only ever tests bit 0x40 of it for "not charging", and
 * that answer checks out against the AC state here, so that use is kept.
 * By 2026-10-31 0x0f/0x10 did answer (260/617 mAh at 43%; 841 cycles), so the
 * pack holds 4.8 of its 54 Wh, and 0x16 had TERMINATE_CHARGE_ALARM (0x4000)
 * set: on AC it sits at 43% and does not charge.
 */
#define SBS_GATE_NOT_CHARGING	0x40

/* EC 0x60: lid (bit 0), AC adapter (bit 1), from the DSDT's EC field list. */
#define ECFLAGS_AC		0x02

/* sysmon refresh runs once per sensor; one transaction batch serves a round. */
#define SBSBAT_MIN_INTERVAL_SEC	2

enum {
	SBSBAT_PRESENT,
	SBSBAT_CHARGE,
	SBSBAT_CHARGING,
	SBSBAT_VOLTAGE,
	SBSBAT_CHARGERATE,
	SBSBAT_DISCHARGERATE,
	/* beyond acpibat(4)'s set: the gauge's own estimates and wear */
	SBSBAT_TIMETOEMPTY,
	SBSBAT_TIMETOFULL,
	SBSBAT_DESIGNCAP,
	SBSBAT_CYCLES,
	SBSBAT_TEMP,
	SBSBAT_NSENSORS
};

struct sbsbat_softc {
	device_t		sc_dev;
	struct acpi_devnode	*sc_node;
	device_t		sc_ecdev;	/* NULL until the EC is found */
	krwlock_t		sc_lock;	/* serializes EC SMBus sequences */
	struct sysmon_envsys	*sc_sme;
	envsys_data_t		sc_sensor[SBSBAT_NSENSORS];
	struct timeval		sc_last;
	/* hw.sbsbat probe registers, for bring-up from userland. */
	int			sc_probe_addr;
	int			sc_probe_cmd;
	int			sc_ec_off;	/* hw.sbsbat.ecoff */
	int			sc_msr;		/* hw.sbsbat.msr */
	int			sc_msr_cpu;	/* hw.sbsbat.msrcpu */
};

static int	sbsbat_match(device_t, cfdata_t, void *);
static void	sbsbat_attach(device_t, device_t, void *);
static int	sbsbat_detach(device_t, int);
static void	sbsbat_init(device_t);

static void	sbsbat_refresh(struct sysmon_envsys *, envsys_data_t *);
static bool	sbsbat_resume(device_t, const pmf_qual_t *);

static int	sbsbat_update(struct sbsbat_softc *, bool);
static int	sbsbat_read_word(struct sbsbat_softc *, uint8_t, uint8_t,
		    uint16_t *);
static int	sbsbat_ec_read(struct sbsbat_softc *, uint8_t, uint8_t *);
static int	sbsbat_ec_write(struct sbsbat_softc *, uint8_t, uint8_t);
static void	sbsbat_find_ec(struct sbsbat_softc *);

static int	sbsbat_sysctl_word(SYSCTLFN_ARGS);

static const struct device_compatible_entry compat_data[] = {
	{ .compat = "ACPI0002" },	/* Smart Battery Subsystem */
	DEVICE_COMPAT_EOL
};

CFATTACH_DECL_NEW(sbsbat, sizeof(struct sbsbat_softc),
    sbsbat_match, sbsbat_attach, sbsbat_detach, NULL);

static int
sbsbat_match(device_t parent, cfdata_t match, void *aux)
{
	struct acpi_attach_args *aa = aux;

	return acpi_compatible_match(aa, compat_data);
}

/*
 * Find the EC, the way thinkpad_acpi(4) does.  Also retried from refresh
 * while it stays NULL, in case the EC attaches after this node.
 */
static void
sbsbat_find_ec(struct sbsbat_softc *sc)
{
	device_t curdev;
	struct deviter di;

	for (curdev = deviter_first(&di, DEVITER_F_ROOT_FIRST);
	    curdev != NULL; curdev = deviter_next(&di))
		if (device_is_a(curdev, "acpiecdt") ||
		    device_is_a(curdev, "acpiec"))
			break;
	deviter_release(&di);

	sc->sc_ecdev = curdev;
}

/*
 * The EC SMBus transaction is a multi-step sequence over shared EC registers,
 * so it must be exclusive against the sysctl probe.  It runs from sysmon's
 * thread and sleeps inside the EC driver, so the guard has to be sleepable: a
 * writer rwlock, not a mutex.
 */
static int
sbsbat_ec_read(struct sbsbat_softc *sc, uint8_t off, uint8_t *val)
{
	ACPI_INTEGER v;

	if (sc->sc_ecdev == NULL || ACPI_FAILURE(acpiec_bus_read(sc->sc_ecdev,
	    off, &v, 1)))
		return EIO;

	*val = (uint8_t)v;
	return 0;
}

static int
sbsbat_ec_write(struct sbsbat_softc *sc, uint8_t off, uint8_t val)
{

	if (sc->sc_ecdev == NULL || ACPI_FAILURE(acpiec_bus_write(sc->sc_ecdev,
	    off, val, 1)))
		return EIO;

	return 0;
}

/* Word read over the EC SMBus host, mirroring the firmware's SMB0.SBRW. */
static int
sbsbat_read_word(struct sbsbat_softc *sc, uint8_t addr, uint8_t cmd,
    uint16_t *val)
{
	uint8_t lo, hi, sts;
	int i, err;

	rw_enter(&sc->sc_lock, RW_WRITER);

	err = 0;
	sts = 0xff;
	for (i = 0; i < ECSMB_IDLE_TRIES; i++) {
		if ((err = sbsbat_ec_read(sc, ECSMB_PTR, &sts)) != 0)
			goto out;
		if (sts == 0)
			break;
		kpause("sbbsy", false, 1, NULL);
	}
	if (sts != 0) {
		err = EBUSY;
		goto out;
	}

	if ((err = sbsbat_ec_write(sc, ECSMB_ADR, addr << 1)) != 0)
		goto out;
	if ((err = sbsbat_ec_write(sc, ECSMB_CMD, cmd)) != 0)
		goto out;
	if ((err = sbsbat_ec_write(sc, ECSMB_PTR, ECSMB_READ_WORD)) != 0)
		goto out;

	sts = 0xff;
	for (i = 0; i < ECSMB_XACT_TRIES; i++) {
		if ((err = sbsbat_ec_read(sc, ECSMB_PTR, &sts)) != 0)
			goto out;
		if (sts == 0)
			break;
		kpause("sbsxct", false, 1, NULL);
	}
	if (sts != 0) {
		err = EBUSY;
		goto out;
	}

	if ((err = sbsbat_ec_read(sc, ECSMB_STS, &sts)) != 0)
		goto out;
	if (sts & 0x1f) {
		err = EIO;
		goto out;
	}

	if ((err = sbsbat_ec_read(sc, ECSMB_DATA, &lo)) != 0)
		goto out;
	if ((err = sbsbat_ec_read(sc, ECSMB_DATA + 1, &hi)) != 0)
		goto out;

	*val = (uint16_t)lo | ((uint16_t)hi << 8);

out:
	rw_exit(&sc->sc_lock);
	return err;
}

static void
sbsbat_invalidate(struct sbsbat_softc *sc, int from)
{
	int i;

	for (i = from; i < SBSBAT_NSENSORS; i++)
		sc->sc_sensor[i].state = ENVSYS_SINVALID;
}

/*
 * One full reading, rate-limited unless `force'.  The individual word reads
 * take sc_lock themselves, so nothing here may be called from interrupt
 * context.
 */
static int
sbsbat_update(struct sbsbat_softc *sc, bool force)
{
	envsys_data_t *e;
	struct timeval now, age;
	uint16_t sel = 0, gate = 0, voltage = 0, current = 0, charge = 0;
	uint16_t full = 0, rel = 0, design = 0, dvolt = 0, avg = 0;
	uint16_t tte = 0xffff, ttf = 0xffff, cycles = 0, temp = 0;
	int64_t full_uwh = 0, cur_uwh = 0;
	int16_t amps;
	uint8_t flags;
	bool ac;
	int err;

	microtime(&now);
	age.tv_sec = SBSBAT_MIN_INTERVAL_SEC;
	age.tv_usec = 0;
	timersub(&now, &age, &now);
	if (!force && timercmp(&now, &sc->sc_last, <) != 0)
		return 0;

	if (sc->sc_ecdev == NULL)
		sbsbat_find_ec(sc);

	/* Selector status first: it says whether any battery is there. */
	err = sbsbat_read_word(sc, SBS_SELECTOR, SBS_SELECTOR_STATUS, &sel);
	if (err != 0) {
		sbsbat_invalidate(sc, SBSBAT_PRESENT);
		goto out;
	}

	sc->sc_sensor[SBSBAT_PRESENT].state = ENVSYS_SVALID;
	sc->sc_sensor[SBSBAT_PRESENT].value_cur = (sel & 0x01);

	if ((sel & 0x01) == 0) {
		sbsbat_invalidate(sc, SBSBAT_CHARGE);
		goto out;
	}

	if (sbsbat_ec_read(sc, 0x60, &flags) != 0) {
		err = EIO;
		sbsbat_invalidate(sc, SBSBAT_CHARGE);
		goto out;
	}
	ac = (flags & ECFLAGS_AC) != 0;

	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_MODE_AND_GATE,
	    &gate)) != 0)
		goto bad;
	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_VOLTAGE,
	    &voltage)) != 0)
		goto bad;
	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_CURRENT,
	    &current)) != 0)
		goto bad;
	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_CHARGE,
	    &charge)) != 0)
		goto bad;
	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_FULLCHARGE,
	    &full)) != 0)
		goto bad;
	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_RELCHARGE,
	    &rel)) != 0)
		goto bad;
	if ((err = sbsbat_read_word(sc, SBS_BATTERY, SBS_DESIGNCAPACITY,
	    &design)) != 0)
		goto bad;
	/* The rest is informational: a failed read leaves that sensor out. */
	(void)sbsbat_read_word(sc, SBS_BATTERY, SBS_DESIGNVOLTAGE, &dvolt);
	(void)sbsbat_read_word(sc, SBS_BATTERY, SBS_AVGCURRENT, &avg);
	(void)sbsbat_read_word(sc, SBS_BATTERY, SBS_AVGTIMETOEMPTY, &tte);
	(void)sbsbat_read_word(sc, SBS_BATTERY, SBS_AVGTIMETOFULL, &ttf);
	(void)sbsbat_read_word(sc, SBS_BATTERY, SBS_CYCLECOUNT, &cycles);
	(void)sbsbat_read_word(sc, SBS_BATTERY, SBS_TEMPERATURE, &temp);

	/* The rates use the gauge's one-minute average when it has one: the
	 * instant current jumps with every radio burst and backlight step. */
	amps = (int16_t)(avg != 0 ? avg : current);

	/*
	 * The Air's battery leaves 0x0f/0x10 at zero (see the register notes
	 * above), so the capacity is derived: from those words when a pack
	 * reports them (mAh with the battery in capacity mode, 10 mWh as the
	 * firmware's AML assumes otherwise), else from the design capacity in
	 * mAh scaled by the live relative charge.  mAh * mV == uWh exactly.
	 */
	if (charge != 0 && full != 0) {
		full_uwh = (int64_t)full * voltage;
		cur_uwh = (int64_t)charge * voltage;
	} else if (design != 0 && rel <= 100) {
		full_uwh = (int64_t)design * voltage;
		cur_uwh = full_uwh * rel / 100;
	}

	e = &sc->sc_sensor[SBSBAT_VOLTAGE];
	e->state = ENVSYS_SVALID;
	e->value_cur = voltage * 1000;			/* mV -> uV */

	e = &sc->sc_sensor[SBSBAT_CHARGE];
	if (full_uwh > 0 && cur_uwh > 0) {
		e->state = ENVSYS_SVALID;
		e->value_cur = cur_uwh;
		e->value_max = full_uwh;
	} else {
		e->state = ENVSYS_SINVALID;
		e->value_cur = 0;
	}

	e = &sc->sc_sensor[SBSBAT_CHARGING];
	e->state = ENVSYS_SVALID;

	sc->sc_sensor[SBSBAT_CHARGERATE].state = ENVSYS_SINVALID;
	sc->sc_sensor[SBSBAT_CHARGERATE].value_cur = 0;
	sc->sc_sensor[SBSBAT_DISCHARGERATE].state = ENVSYS_SINVALID;
	sc->sc_sensor[SBSBAT_DISCHARGERATE].value_cur = 0;

	if (ac && (gate & SBS_GATE_NOT_CHARGING) == 0) {
		/* The firmware's UBST: on AC with the gate bit idle the
		 * battery is charging. */
		e->value_cur = 1;
		e = &sc->sc_sensor[SBSBAT_CHARGERATE];
		e->state = ENVSYS_SVALID;
		e->value_cur = (int64_t)abs(amps) * voltage;	/* mA*mV = uW */
	} else if (!ac) {
		e->value_cur = 0;
		e = &sc->sc_sensor[SBSBAT_DISCHARGERATE];
		e->state = ENVSYS_SVALID;
		e->value_cur = (int64_t)abs(amps) * voltage;
	} else {
		/* On AC with the gate bit set: full, nothing flowing. */
		e->value_cur = 0;
	}

	/* minutes; 0xffff is the gauge's "not in that direction" */
	e = &sc->sc_sensor[SBSBAT_TIMETOEMPTY];
	e->state = tte != 0xffff ? ENVSYS_SVALID : ENVSYS_SINVALID;
	e->value_cur = tte;
	e = &sc->sc_sensor[SBSBAT_TIMETOFULL];
	e->state = ttf != 0xffff ? ENVSYS_SVALID : ENVSYS_SINVALID;
	e->value_cur = ttf;
	e = &sc->sc_sensor[SBSBAT_DESIGNCAP];
	e->state = design != 0 ? ENVSYS_SVALID : ENVSYS_SINVALID;
	e->value_cur = (int64_t)design * (dvolt != 0 ? dvolt : voltage);
	e = &sc->sc_sensor[SBSBAT_CYCLES];
	e->state = cycles != 0 && cycles != 0xffff ? ENVSYS_SVALID :
	    ENVSYS_SINVALID;
	e->value_cur = cycles;
	e = &sc->sc_sensor[SBSBAT_TEMP];
	e->state = temp > 2000 && temp < 4000 ? ENVSYS_SVALID : ENVSYS_SINVALID;
	e->value_cur = (int32_t)temp * 100000;		/* 0.1 K -> uK */

out:
	microtime(&sc->sc_last);
	return err;

bad:
	sbsbat_invalidate(sc, SBSBAT_CHARGE);
	goto out;
}

static void
sbsbat_refresh(struct sysmon_envsys *sme, envsys_data_t *edata)
{
	struct sbsbat_softc *sc = sme->sme_cookie;

	(void)sbsbat_update(sc, false);
}

static bool
sbsbat_resume(device_t dv, const pmf_qual_t *qual)
{
	struct sbsbat_softc *sc = device_private(dv);

	sbsbat_invalidate(sc, SBSBAT_PRESENT);
	timerclear(&sc->sc_last);
	return true;
}

/*
 * hw.sbsbat.word: reading it performs one live word read at hw.sbsbat.addr /
 * hw.sbsbat.cmd, so the bus can be probed from userland without a new kernel.
 */
static int
sbsbat_sysctl_word(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct sbsbat_softc *sc = node.sysctl_data;
	uint16_t w = 0;
	int val, err;

	err = sbsbat_read_word(sc, sc->sc_probe_addr & 0xff,
	    sc->sc_probe_cmd & 0xff, &w);
	val = (err == 0) ? w : err;

	node.sysctl_data = &val;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

/* hw.sbsbat.ecbyte: one live EC RAM read at hw.sbsbat.ecoff. */
static int
sbsbat_sysctl_ecbyte(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct sbsbat_softc *sc = node.sysctl_data;
	uint8_t b = 0;
	int val, err;

	rw_enter(&sc->sc_lock, RW_WRITER);
	err = sbsbat_ec_read(sc, sc->sc_ec_off & 0xff, &b);
	rw_exit(&sc->sc_lock);
	val = (err == 0) ? b : -err;

	node.sysctl_data = &val;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

/*
 * hw.sbsbat.msrval: the MSR at hw.sbsbat.msr, read on CPU hw.sbsbat.msrcpu;
 * a write goes to every CPU. The battery's power state reaches the CPU as
 * throttling (the SMC's BD PROCHOT on a worn pack), which only MSRs show, and
 * the image has no MSR tool.
 */
struct sbsbat_msr {
	u_int		msr;
	uint64_t	val;
	int		err;
};

static void
sbsbat_msr_read_xc(void *a, void *b)
{
	struct sbsbat_msr *m = a;

	m->err = rdmsr_safe(m->msr, &m->val);
}

static void
sbsbat_msr_write_xc(void *a, void *b)
{
	struct sbsbat_msr *m = a;
	uint64_t old;

	if (rdmsr_safe(m->msr, &old) == 0)
		wrmsr(m->msr, m->val);
}

static int
sbsbat_sysctl_msrval(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	struct sbsbat_softc *sc = node.sysctl_data;
	struct sbsbat_msr m = { .msr = (u_int)sc->sc_msr };
	struct cpu_info *ci;
	uint64_t val;
	int err;

	ci = cpu_lookup(sc->sc_msr_cpu);
	if (ci == NULL)
		return ENXIO;
	xc_wait(xc_unicast(0, sbsbat_msr_read_xc, &m, NULL, ci));
	if (m.err != 0)
		return EIO;
	val = m.val;
	node.sysctl_data = &val;
	err = sysctl_lookup(SYSCTLFN_CALL(&node));
	if (err != 0 || newp == NULL)
		return err;
	m.val = val;
	xc_wait(xc_broadcast(0, sbsbat_msr_write_xc, &m, NULL));
	return 0;
}

/*
 * The MacBookAir7,2 firmware gates its EC methods on EC.ECOK, which only the
 * EC's _REG sets: the lid's _PSW (wake on lid open, EC RAM 0x68 bit 0) among
 * them. The EC handler is installed from the ECDT, where _REG may never run.
 */
#define SBSBAT_EC_PATH	"\\_SB.PCI0.LPCB.EC"

static int
sbsbat_ecok(void)
{
	ACPI_INTEGER v;

	if (ACPI_FAILURE(acpi_eval_integer(NULL, SBSBAT_EC_PATH ".ECOK", &v)))
		return -1;
	return (int)v;
}

static int
sbsbat_sysctl_ecok(SYSCTLFN_ARGS)
{
	struct sysctlnode node = *rnode;
	int val = sbsbat_ecok();

	node.sysctl_data = &val;
	return sysctl_lookup(SYSCTLFN_CALL(&node));
}

static void
sbsbat_ec_reg(struct sbsbat_softc *sc)
{
	ACPI_HANDLE h;
	ACPI_STATUS rv;
	int before = sbsbat_ecok();

	if (before != 0)
		return;
	if (ACPI_FAILURE(AcpiGetHandle(NULL, SBSBAT_EC_PATH, &h)))
		return;
	rv = AcpiExecuteRegMethods(h, ACPI_ADR_SPACE_EC);
	aprint_normal_dev(sc->sc_dev, "EC _REG had not run: ran it (%s), ECOK now %d\n",
	    AcpiFormatException(rv), sbsbat_ecok());
}

static void
sbsbat_attach(device_t parent, device_t self, void *aux)
{
	struct sbsbat_softc *sc = device_private(self);
	struct acpi_attach_args *aa = aux;

	sc->sc_dev = self;
	sc->sc_node = aa->aa_node;
	sc->sc_probe_addr = SBS_BATTERY;
	sc->sc_probe_cmd = SBS_VOLTAGE;

	aprint_normal_dev(self, "smart battery behind the EC SMBus host\n");

	rw_init(&sc->sc_lock);

	sbsbat_find_ec(sc);
	if (sc->sc_ecdev != NULL)
		aprint_normal_dev(self, "using EC at %s\n",
		    device_xname(sc->sc_ecdev));
	else
		aprint_error_dev(self, "no EC device found (yet)\n");

	/*
	 * The EC SMBus sequences sleep in the EC driver behind GPE-driven
	 * completions, which is not available yet during autoconf: defer the
	 * sysmon setup and the first reading, like acpibat(4) does.
	 */
	config_interrupts(self, sbsbat_init);
}

static void
sbsbat_init(device_t self)
{
	struct sbsbat_softc *sc = device_private(self);
	const struct sysctlnode *rnode;
	int i;

	if (sc->sc_ecdev == NULL)
		sbsbat_find_ec(sc);
	aprint_normal_dev(self, "EC.ECOK %d\n", sbsbat_ecok());
	sbsbat_ec_reg(sc);

	/* The sensor set matches acpibat(4)'s, so existing envstat consumers
	 * parse it unchanged; "charge" carries the percentage envstat derives
	 * from value_max. */
	for (i = 0; i < SBSBAT_NSENSORS; i++)
		sc->sc_sensor[i].state = ENVSYS_SINVALID;

	sc->sc_sensor[SBSBAT_PRESENT].units = ENVSYS_INDICATOR;
	sc->sc_sensor[SBSBAT_CHARGE].units = ENVSYS_SWATTHOUR;
	sc->sc_sensor[SBSBAT_CHARGING].units = ENVSYS_BATTERY_CHARGE;
	sc->sc_sensor[SBSBAT_VOLTAGE].units = ENVSYS_SVOLTS_DC;
	sc->sc_sensor[SBSBAT_CHARGERATE].units = ENVSYS_SWATTS;
	sc->sc_sensor[SBSBAT_DISCHARGERATE].units = ENVSYS_SWATTS;
	sc->sc_sensor[SBSBAT_TIMETOEMPTY].units = ENVSYS_INTEGER;
	sc->sc_sensor[SBSBAT_TIMETOFULL].units = ENVSYS_INTEGER;
	sc->sc_sensor[SBSBAT_DESIGNCAP].units = ENVSYS_SWATTHOUR;
	sc->sc_sensor[SBSBAT_CYCLES].units = ENVSYS_INTEGER;
	sc->sc_sensor[SBSBAT_TEMP].units = ENVSYS_STEMP;

	(void)strlcpy(sc->sc_sensor[SBSBAT_PRESENT].desc, "present",
	    sizeof(sc->sc_sensor[SBSBAT_PRESENT].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_CHARGE].desc, "charge",
	    sizeof(sc->sc_sensor[SBSBAT_CHARGE].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_CHARGING].desc, "charging",
	    sizeof(sc->sc_sensor[SBSBAT_CHARGING].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_VOLTAGE].desc, "voltage",
	    sizeof(sc->sc_sensor[SBSBAT_VOLTAGE].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_CHARGERATE].desc, "charge rate",
	    sizeof(sc->sc_sensor[SBSBAT_CHARGERATE].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_DISCHARGERATE].desc, "discharge rate",
	    sizeof(sc->sc_sensor[SBSBAT_DISCHARGERATE].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_TIMETOEMPTY].desc, "minutes to empty",
	    sizeof(sc->sc_sensor[SBSBAT_TIMETOEMPTY].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_TIMETOFULL].desc, "minutes to full",
	    sizeof(sc->sc_sensor[SBSBAT_TIMETOFULL].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_DESIGNCAP].desc, "design cap",
	    sizeof(sc->sc_sensor[SBSBAT_DESIGNCAP].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_CYCLES].desc, "cycle count",
	    sizeof(sc->sc_sensor[SBSBAT_CYCLES].desc));
	(void)strlcpy(sc->sc_sensor[SBSBAT_TEMP].desc, "temperature",
	    sizeof(sc->sc_sensor[SBSBAT_TEMP].desc));

	sc->sc_sensor[SBSBAT_CHARGE].flags |=
	    ENVSYS_FPERCENT | ENVSYS_FVALID_MAX;
	sc->sc_sensor[SBSBAT_VOLTAGE].flags = ENVSYS_FMONNOTSUPP;
	sc->sc_sensor[SBSBAT_CHARGERATE].flags =
	    ENVSYS_FMONNOTSUPP | ENVSYS_FHAS_ENTROPY;
	sc->sc_sensor[SBSBAT_DISCHARGERATE].flags =
	    ENVSYS_FMONNOTSUPP | ENVSYS_FHAS_ENTROPY;
	for (i = SBSBAT_TIMETOEMPTY; i < SBSBAT_NSENSORS; i++)
		sc->sc_sensor[i].flags = ENVSYS_FMONNOTSUPP;

	sc->sc_sme = sysmon_envsys_create();
	for (i = 0; i < SBSBAT_NSENSORS; i++)
		if (sysmon_envsys_sensor_attach(sc->sc_sme,
		    &sc->sc_sensor[i]) != 0)
			goto fail;

	sc->sc_sme->sme_name = device_xname(self);
	sc->sc_sme->sme_cookie = sc;
	sc->sc_sme->sme_class = SME_CLASS_BATTERY;
	sc->sc_sme->sme_flags = SME_POLL_ONLY;
	sc->sc_sme->sme_refresh = sbsbat_refresh;

	if (sysmon_envsys_register(sc->sc_sme) != 0) {
		sysmon_envsys_destroy(sc->sc_sme);
		sc->sc_sme = NULL;
		goto fail;
	}

	if (!pmf_device_register(self, NULL, sbsbat_resume))
		aprint_error_dev(self, "couldn't register pmf hooks\n");

	if (sysctl_createv(NULL, 0, NULL, &rnode, 0, CTLTYPE_NODE, "sbsbat",
	    SYSCTL_DESCR("SBS battery behind the EC SMBus host"), NULL, 0,
	    NULL, 0, CTL_HW, CTL_CREATE, CTL_EOL) == 0) {
		(void)sysctl_createv(NULL, 0, &rnode, NULL, CTLFLAG_READWRITE,
		    CTLTYPE_INT, "addr",
		    SYSCTL_DESCR("SMBus address of the word probe"),
		    NULL, 0, &sc->sc_probe_addr, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, CTLFLAG_READWRITE,
		    CTLTYPE_INT, "cmd",
		    SYSCTL_DESCR("SBS register of the word probe"),
		    NULL, 0, &sc->sc_probe_cmd, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, 0, CTLTYPE_INT,
		    "word",
		    SYSCTL_DESCR("live word read at addr/cmd"),
		    sbsbat_sysctl_word, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, CTLFLAG_READWRITE,
		    CTLTYPE_INT, "ecoff",
		    SYSCTL_DESCR("EC RAM offset of the byte probe"),
		    NULL, 0, &sc->sc_ec_off, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, 0, CTLTYPE_INT,
		    "ecbyte",
		    SYSCTL_DESCR("live EC RAM byte at ecoff"),
		    sbsbat_sysctl_ecbyte, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, 0, CTLTYPE_INT,
		    "ecok",
		    SYSCTL_DESCR("the firmware's EC.ECOK (-1: no such name)"),
		    sbsbat_sysctl_ecok, 0, NULL, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, CTLFLAG_READWRITE,
		    CTLTYPE_INT, "msr",
		    SYSCTL_DESCR("MSR of the msrval probe"),
		    NULL, 0, &sc->sc_msr, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, CTLFLAG_READWRITE,
		    CTLTYPE_INT, "msrcpu",
		    SYSCTL_DESCR("CPU the msrval probe reads on"),
		    NULL, 0, &sc->sc_msr_cpu, 0, CTL_CREATE, CTL_EOL);
		(void)sysctl_createv(NULL, 0, &rnode, NULL, CTLFLAG_READWRITE,
		    CTLTYPE_QUAD, "msrval",
		    SYSCTL_DESCR("live MSR read (write: all CPUs)"),
		    sbsbat_sysctl_msrval, 0, (void *)sc, 0, CTL_CREATE, CTL_EOL);
	}

	(void)sbsbat_update(sc, true);

	return;

fail:
	aprint_error_dev(self, "failed to initialize sysmon\n");
	if (sc->sc_sme != NULL) {
		sysmon_envsys_destroy(sc->sc_sme);
		sc->sc_sme = NULL;
	}
}

static int
sbsbat_detach(device_t self, int flags)
{
	struct sbsbat_softc *sc = device_private(self);

	pmf_device_deregister(self);
	if (sc->sc_sme != NULL) {
		sysmon_envsys_unregister(sc->sc_sme);
		sc->sc_sme = NULL;
	}
	rw_destroy(&sc->sc_lock);

	return 0;
}

MODULE(MODULE_CLASS_DRIVER, sbsbat, "sysmon_envsys");

#ifdef _MODULE
#include "ioconf.c"
#endif

static int
sbsbat_modcmd(modcmd_t cmd, void *aux)
{
	int rv = 0;

	switch (cmd) {
	case MODULE_CMD_INIT:
#ifdef _MODULE
		rv = config_init_component(cfdriver_ioconf_sbsbat,
		    cfattach_ioconf_sbsbat, cfdata_ioconf_sbsbat);
#endif
		break;
	case MODULE_CMD_FINI:
#ifdef _MODULE
		rv = config_fini_component(cfdriver_ioconf_sbsbat,
		    cfattach_ioconf_sbsbat, cfdata_ioconf_sbsbat);
#endif
		break;
	default:
		rv = ENOTTY;
		break;
	}

	return rv;
}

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
 * Apple SMC power sensors: every readable `P...' key (PSTR system total,
 * PDTR DC in, PC0C/PCPC CPU, PCPG GPU, PBLC backlight, ... - the set differs
 * per model) as an envsys watt sensor named after the key.  The battery only
 * meters the machine while it discharges; on AC these are the only power
 * reading there is.
 *
 * Values come as `flt ' (little-endian IEEE single, newer SMCs), `spXY'
 * (signed big-endian fixed point, X integer and Y fraction bits, both hex
 * digits) or `fpXY' (the unsigned form).  Other types are skipped.
 */

#include <sys/cdefs.h>
__KERNEL_RCSID(0, "$Id$");

#include <sys/param.h>
#include <sys/device.h>
#include <sys/kmem.h>
#include <sys/systm.h>

#include <dev/ic/apple_smc.h>

#include <dev/sysmon/sysmonvar.h>

#define SMCPWR_MAX	48

struct smcpwr_sensor {
	struct apple_smc_key	*key;
	envsys_data_t		data;
};

struct smcpwr_softc {
	device_t		sc_dev;
	struct apple_smc_tag	*sc_smc;
	struct sysmon_envsys	*sc_sme;
	struct smcpwr_sensor	*sc_sensors;
	u_int			sc_nsensors;
};

static int	smcpwr_match(device_t, cfdata_t, void *);
static void	smcpwr_attach(device_t, device_t, void *);
static int	smcpwr_detach(device_t, int);
static void	smcpwr_refresh(struct sysmon_envsys *, envsys_data_t *);

CFATTACH_DECL_NEW(smcpwr, sizeof(struct smcpwr_softc),
    smcpwr_match, smcpwr_attach, smcpwr_detach, NULL);

static int
hexdigit(char c)
{

	if (c >= '0' && c <= '9')
		return c - '0';
	if (c >= 'a' && c <= 'f')
		return c - 'a' + 10;
	return -1;
}

/* A type we can turn into microwatts. */
static bool
smcpwr_type_ok(const struct apple_smc_desc *d)
{

	if ((d->asd_flags & APPLE_SMC_FLAG_READ) == 0)
		return false;
	if (memcmp(d->asd_type, "flt ", 4) == 0)
		return d->asd_size == 4;
	if ((d->asd_type[0] == 's' || d->asd_type[0] == 'f') &&
	    d->asd_type[1] == 'p' && hexdigit(d->asd_type[2]) >= 0 &&
	    hexdigit(d->asd_type[3]) >= 0)
		return d->asd_size == 2;
	return false;
}

/* IEEE single to microunits without the FPU. */
static int64_t
flt_to_micro(uint32_t f)
{
	int64_t m, v;
	int e;

	e = (int)((f >> 23) & 0xff);
	if (e == 0 || e == 0xff)
		return 0;		/* zero, denormal, inf, NaN */
	m = (int64_t)((f & 0x7fffff) | 0x800000) * 1000000;
	e -= 127 + 23;
	if (e >= 0)
		v = e > 8 ? INT32_MAX : m << e;	/* > 2^31 W: not a power */
	else
		v = e < -63 ? 0 : m >> -e;
	return (f & 0x80000000) ? -v : v;
}

static int
smcpwr_read(struct smcpwr_softc *sc, const struct apple_smc_key *key,
    int64_t *uw)
{
	const struct apple_smc_desc *d = apple_smc_key_desc(key);
	uint8_t b[4];
	uint16_t w;
	int err, frac;

	if (d->asd_size == 4) {
		if ((err = apple_smc_read_key(sc->sc_smc, key, b, 4)) != 0)
			return err;
		*uw = flt_to_micro((uint32_t)b[0] | (uint32_t)b[1] << 8 |
		    (uint32_t)b[2] << 16 | (uint32_t)b[3] << 24);
		return 0;
	}
	if ((err = apple_smc_read_key_2(sc->sc_smc, key, &w)) != 0)
		return err;
	frac = hexdigit(d->asd_type[3]);
	if (d->asd_type[0] == 's')
		*uw = ((int64_t)(int16_t)w * 1000000) >> frac;
	else
		*uw = ((int64_t)w * 1000000) >> frac;
	return 0;
}

/* Take `key' as a sensor if it reads as power now; else release it. */
static bool
smcpwr_add(struct smcpwr_softc *sc, struct apple_smc_key *key)
{
	const struct apple_smc_desc *d = apple_smc_key_desc(key);
	envsys_data_t *e;
	int64_t uw;
	int err = -1;

	if (sc->sc_nsensors >= SMCPWR_MAX || !smcpwr_type_ok(d) ||
	    (err = smcpwr_read(sc, key, &uw)) != 0) {
		aprint_debug_dev(sc->sc_dev, "%s: type %.4s size %u flags %#x "
		    "skipped (%d)\n", apple_smc_key_name(key), d->asd_type,
		    d->asd_size, d->asd_flags, err);
		apple_smc_release_key(sc->sc_smc, key);
		return false;
	}
	e = &sc->sc_sensors[sc->sc_nsensors].data;
	e->units = ENVSYS_SWATTS;
	e->state = ENVSYS_SINVALID;
	e->flags = ENVSYS_FMONNOTSUPP;
	(void)strlcpy(e->desc, apple_smc_key_name(key), MIN(sizeof(e->desc), 5));
	if (sysmon_envsys_sensor_attach(sc->sc_sme, e) != 0) {
		apple_smc_release_key(sc->sc_smc, key);
		return false;
	}
	sc->sc_sensors[sc->sc_nsensors++].key = key;
	return true;
}

/* Known power keys across Intel MacBooks, for when the key index won't search. */
static const char *const smcpwr_known[] = {
	"PSTR", "PDTR", "PC0C", "PC0R", "PCPC", "PCPG", "PCPT", "PCTR", "PPBR",
	"PBLC", "PDBR", "PZ0E", "PZ1E", "PHPC", "PMTR",
};

static int
smcpwr_match(device_t parent, cfdata_t match, void *aux)
{

	return 1;
}

static void
smcpwr_attach(device_t parent, device_t self, void *aux)
{
	struct smcpwr_softc *sc = device_private(self);
	const struct apple_smc_attach_args *asa = aux;
	struct apple_smc_key *key;
	uint32_t pstart = 0, qstart = 0, i;
	int perr, qerr;
	u_int k;

	sc->sc_dev = self;
	sc->sc_smc = asa->asa_smc;
	aprint_naive("\n");
	aprint_normal(": Apple SMC power sensors\n");

	sc->sc_sensors = kmem_zalloc(sizeof(*sc->sc_sensors) * SMCPWR_MAX,
	    KM_SLEEP);
	sc->sc_sme = sysmon_envsys_create();

	/* a key that cannot be read now never will be: smcpwr_add leaves it out */
	perr = apple_smc_key_search(sc->sc_smc, "P\0\0\0", &pstart);
	qerr = apple_smc_key_search(sc->sc_smc, "Q\0\0\0", &qstart);
	if (perr == 0 && qerr == 0)
		for (i = pstart; i < qstart; i++)
			if (apple_smc_nth_key(sc->sc_smc, i, NULL, &key) == 0)
				(void)smcpwr_add(sc, key);
	aprint_normal_dev(self, "%u keys, P.. at [%u, %u) (search %d/%d): "
	    "%u readable\n", apple_smc_nkeys(sc->sc_smc), pstart, qstart,
	    perr, qerr, sc->sc_nsensors);
	if (sc->sc_nsensors == 0) {
		for (k = 0; k < __arraycount(smcpwr_known); k++) {
			int err = apple_smc_named_key(sc->sc_smc,
			    smcpwr_known[k], NULL, &key);
			if (err != 0) {
				aprint_normal_dev(self, "%s: %d\n",
				    smcpwr_known[k], err);
				continue;
			}
			aprint_normal_dev(self, "%s: type %.4s size %u flags %#x\n",
			    smcpwr_known[k], apple_smc_key_desc(key)->asd_type,
			    apple_smc_key_desc(key)->asd_size,
			    apple_smc_key_desc(key)->asd_flags);
			(void)smcpwr_add(sc, key);
		}
		aprint_normal_dev(self, "by name: %u readable\n",
		    sc->sc_nsensors);
	}
	if (sc->sc_nsensors == 0)
		goto fail;

	sc->sc_sme->sme_name = device_xname(self);
	sc->sc_sme->sme_cookie = sc;
	sc->sc_sme->sme_refresh = smcpwr_refresh;
	if (sysmon_envsys_register(sc->sc_sme) == 0)
		return;
	aprint_error_dev(self, "unable to register with sysmon\n");
fail:
	sysmon_envsys_destroy(sc->sc_sme);
	sc->sc_sme = NULL;
}

static int
smcpwr_detach(device_t self, int flags)
{
	struct smcpwr_softc *sc = device_private(self);
	u_int i;

	if (sc->sc_sme != NULL)
		sysmon_envsys_unregister(sc->sc_sme);
	for (i = 0; i < sc->sc_nsensors; i++)
		apple_smc_release_key(sc->sc_smc, sc->sc_sensors[i].key);
	if (sc->sc_sensors != NULL)
		kmem_free(sc->sc_sensors, sizeof(*sc->sc_sensors) * SMCPWR_MAX);
	return 0;
}

static void
smcpwr_refresh(struct sysmon_envsys *sme, envsys_data_t *e)
{
	struct smcpwr_softc *sc = sme->sme_cookie;
	int64_t uw;

	if (e->sensor >= sc->sc_nsensors ||
	    smcpwr_read(sc, sc->sc_sensors[e->sensor].key, &uw) != 0) {
		e->state = ENVSYS_SINVALID;
		return;
	}
	e->value_cur = (int32_t)MAX(MIN(uw, INT32_MAX), INT32_MIN);
	e->state = ENVSYS_SVALID;
}

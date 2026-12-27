#!/usr/bin/env python3
"""
Patch NetBSD's sys/dev/pci/gffb.c: an Apple LCD's backlight, driven by the GPU the
way Linux's nvidiafb does it (nv_backlight.c).

    patch-gffb.py path/to/sys/dev/pci/gffb.c     (idempotent; each stage has a marker)

gffb (the GeForce2 MX of the iMac G4, PowerMac4,2) had no SVIDEO and no
backlight control, so mrsd's standby blanking could only draw a black frame
and the backlight stayed lit. On Macs whose Open Firmware says
backlight-control = "mnca" the GPU drives the backlight itself:

    PMC     0x10f0   bit 31 backlight on, bits 30:16 PWM level (0x158-0x534)
    PCRTC0  0x081c   bit 0 backlight
    PRAMDAC 0x0848   flat panel control; 0x20000022 with the sync bits clear is off

Stage 1 (MRS_GFFB_BACKLIGHT): WSDISPLAYIO_SVIDEO off saves the three and writes
Linux's level-0 values, on writes the saved values back; GVIDEO reports it.
Measured on the iMac G4: 0x84540535 / 0x00005655 / 0x10000011 -> 0x00000535 /
0x00005650 / 0x20000022, the panel goes fully dark, and comes back.

Stage 2 (MRS_GFFB_BRIGHTNESS): WSDISPLAYIO_PARAM_BRIGHTNESS is the PWM level as
0-255 over 0x158-0x534 (wsconsctl, mrsd's F1/F2), WSDISPLAYIO_PARAM_BACKLIGHT
the on/off switch.

The control is used only when the PWM's enable bit is set at attach, which is
what a GPU-driven panel backlight looks like.
"""
import sys

p = sys.argv[1]
s = open(p).read()
stage1 = "MRS_GFFB_BACKLIGHT" not in s
stage2 = "MRS_GFFB_BRIGHTNESS" not in s
stage3 = "MRS_GFFB_PREFETCHABLE" not in s
if not stage1 and not stage2 and not stage3:
    print("gffb.c: patches already applied")
    sys.exit(0)


def sub(old, new):
    global s
    assert s.count(old) == 1, "gffb.c changed: anchor not unique: %r" % old[:60]
    s = s.replace(old, new)


STAGE1 = [
("""	bus_size_t sc_fbsize, sc_regsize;
""", """	bus_size_t sc_fbsize, sc_regsize;
	int sc_bl, sc_video_on;		/* MRS_GFFB_BACKLIGHT */
	uint32_t sc_bl_pmc, sc_bl_crtc, sc_bl_fp;
"""),
("""#define GFFB_WRITE_4(o, v) bus_space_write_4(sc->sc_memt, sc->sc_regh, (o), (v))
""", """#define GFFB_WRITE_4(o, v) bus_space_write_4(sc->sc_memt, sc->sc_regh, (o), (v))

/* MRS_GFFB_BACKLIGHT: an Apple "mnca" panel's backlight, as in Linux nv_backlight.c */
#define GFFB_BL_PMC	(GFFB_PMC + 0x10f0)	/* bit 31 on, 30:16 PWM level */
#define GFFB_BL_CRTC	(GFFB_CRTC0 + 0x081c)	/* bit 0 backlight */
#define GFFB_BL_FP	(GFFB_RAMDAC0 + 0x0848)	/* flat panel control */
"""),
("""	sc->sc_vramsize = GFFB_READ_4(GFFB_VRAM) & 0xfff00000;
""", """	sc->sc_vramsize = GFFB_READ_4(GFFB_VRAM) & 0xfff00000;
	/* MRS_GFFB_BACKLIGHT: the PWM is on when the GPU drives the panel's backlight */
	sc->sc_video_on = 1;
	sc->sc_bl = (GFFB_READ_4(GFFB_BL_PMC) & 0x80000000) != 0;
	if (sc->sc_bl)
		aprint_normal_dev(sc->sc_dev, "backlight on the GPU PWM\\n");
"""),
("""static int
gffb_ioctl(void *v, void *vs, u_long cmd, void *data, int flag, struct lwp *l)
{""", """/* MRS_GFFB_BACKLIGHT: panel and backlight off, or back to how they were. */
static void
gffb_set_video(struct gffb_softc *sc, int on)
{
	if (!sc->sc_bl || on == sc->sc_video_on)
		return;
	if (!on) {
		sc->sc_bl_pmc = GFFB_READ_4(GFFB_BL_PMC);
		sc->sc_bl_crtc = GFFB_READ_4(GFFB_BL_CRTC);
		sc->sc_bl_fp = GFFB_READ_4(GFFB_BL_FP);
		GFFB_WRITE_4(GFFB_BL_CRTC, sc->sc_bl_crtc & 0xfffffffc);
		GFFB_WRITE_4(GFFB_BL_PMC, sc->sc_bl_pmc & 0x0000ffff);
		GFFB_WRITE_4(GFFB_BL_FP, (sc->sc_bl_fp & 0xcfffffcc) | 0x20000022);
	} else {
		GFFB_WRITE_4(GFFB_BL_CRTC, sc->sc_bl_crtc);
		GFFB_WRITE_4(GFFB_BL_PMC, sc->sc_bl_pmc);
		GFFB_WRITE_4(GFFB_BL_FP, sc->sc_bl_fp);
	}
	sc->sc_video_on = on;
}

static int
gffb_ioctl(void *v, void *vs, u_long cmd, void *data, int flag, struct lwp *l)
{"""),
("""	case WSDISPLAYIO_SMODE: {
""", """	case WSDISPLAYIO_SVIDEO:	/* MRS_GFFB_BACKLIGHT */
		if (!sc->sc_bl)
			return EPASSTHROUGH;
		gffb_set_video(sc, *(u_int *)data == WSDISPLAYIO_VIDEO_ON);
		return 0;

	case WSDISPLAYIO_GVIDEO:
		if (!sc->sc_bl)
			return EPASSTHROUGH;
		*(u_int *)data = sc->sc_video_on ?
		    WSDISPLAYIO_VIDEO_ON : WSDISPLAYIO_VIDEO_OFF;
		return 0;

	case WSDISPLAYIO_SMODE: {
"""),
# Back on the console (mrsd exited while blanked): show it.
("""			if(new_mode == WSDISPLAYIO_MODE_EMUL) {
""", """			if(new_mode == WSDISPLAYIO_MODE_EMUL) {
				gffb_set_video(sc, 1);	/* MRS_GFFB_BACKLIGHT */
"""),
]

STAGE2 = [
("""static int
gffb_ioctl(void *v, void *vs, u_long cmd, void *data, int flag, struct lwp *l)
{""", """/* MRS_GFFB_BRIGHTNESS: PMC 0x10f0 bits 30:16, Linux's usable range, as 0-255. */
#define GFFB_BL_MIN	0x158
#define GFFB_BL_MAX	0x534

static int
gffb_get_brightness(struct gffb_softc *sc)
{
	uint32_t pmc = sc->sc_video_on ? GFFB_READ_4(GFFB_BL_PMC) : sc->sc_bl_pmc;
	int lvl = (pmc >> 16) & 0x7fff;

	if (lvl <= GFFB_BL_MIN)
		return 0;
	if (lvl >= GFFB_BL_MAX)
		return 255;
	return (lvl - GFFB_BL_MIN) * 255 / (GFFB_BL_MAX - GFFB_BL_MIN);
}

static void
gffb_set_brightness(struct gffb_softc *sc, int v)
{
	uint32_t lvl = GFFB_BL_MIN + v * (GFFB_BL_MAX - GFFB_BL_MIN) / 255;

	/* blanked: change what video-on puts back */
	if (!sc->sc_video_on) {
		sc->sc_bl_pmc = (sc->sc_bl_pmc & 0x8000ffff) | (lvl << 16);
		return;
	}
	GFFB_WRITE_4(GFFB_BL_PMC,
	    (GFFB_READ_4(GFFB_BL_PMC) & 0x8000ffff) | (lvl << 16));
}

static int
gffb_ioctl(void *v, void *vs, u_long cmd, void *data, int flag, struct lwp *l)
{"""),
("""	case WSDISPLAYIO_SVIDEO:	/* MRS_GFFB_BACKLIGHT */
""", """	case WSDISPLAYIO_GETPARAM: {	/* MRS_GFFB_BRIGHTNESS */
		struct wsdisplay_param *dp = data;

		if (!sc->sc_bl)
			return EPASSTHROUGH;
		switch (dp->param) {
		case WSDISPLAYIO_PARAM_BRIGHTNESS:
			dp->min = 0;
			dp->max = 255;
			dp->curval = gffb_get_brightness(sc);
			return 0;
		case WSDISPLAYIO_PARAM_BACKLIGHT:
			dp->min = 0;
			dp->max = 1;
			dp->curval = sc->sc_video_on;
			return 0;
		}
		return EPASSTHROUGH;
	}

	case WSDISPLAYIO_SETPARAM: {
		struct wsdisplay_param *dp = data;

		if (!sc->sc_bl)
			return EPASSTHROUGH;
		switch (dp->param) {
		case WSDISPLAYIO_PARAM_BRIGHTNESS:
			gffb_set_brightness(sc, uimax(0, uimin(dp->curval, 255)));
			return 0;
		case WSDISPLAYIO_PARAM_BACKLIGHT:
			gffb_set_video(sc, dp->curval != 0);
			return 0;
		}
		return EPASSTHROUGH;
	}

	case WSDISPLAYIO_SVIDEO:	/* MRS_GFFB_BACKLIGHT */
"""),
]

# The console's own mapping is prefetchable already. Without the guarded bit the CPU gathers stores
# into bursts: 166 MB/s instead of 126 on the iMac G4, 3 ms less for a video frame.
STAGE3 = [
("""		pa = bus_space_mmap(sc->sc_memt, sc->sc_fb + offset + 0x2000,
		    0, prot, BUS_SPACE_MAP_LINEAR);
""", """		pa = bus_space_mmap(sc->sc_memt, sc->sc_fb + offset + 0x2000,
		    0, prot, BUS_SPACE_MAP_LINEAR |
		    BUS_SPACE_MAP_PREFETCHABLE);	/* MRS_GFFB_PREFETCHABLE */
"""),
]

for old, new in (STAGE1 if stage1 else []) + (STAGE2 if stage2 else []) + (STAGE3 if stage3 else []):
    sub(old, new)
open(p, "w").write(s)
print("gffb.c: patched")

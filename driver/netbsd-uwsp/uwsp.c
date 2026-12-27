/*
 * uwsp - Apple "Wellspring" multitouch trackpads (MacBook Air/Pro 2008-2015, USB).
 *
 * These pads present themselves as a plain USB mouse until a mode switch asks for raw finger
 * data. NetBSD's uatp(4) only covers the older Fountain/Geyser pads, so on a Wellspring the
 * pointer works (as a boot mouse through ums(4)) but without scrolling or any finger count.
 * This driver takes the pad's HID interface, switches it to raw mode, parses the finger blocks
 * (layout from Linux bcm5974, see the table below) and feeds wsmouse(4) with pointer motion,
 * two-finger scroll, taps and one-shot buttons for three/four-finger gestures; the tracking
 * itself is in uwsp_gesture.h, which is tested on a host (uwsp_test.c).
 *
 * Button numbers beyond 0/1/2 are gestures (see uwsp_gesture.h); mrsd turns them into Mac
 * shortcuts.
 */
#include <sys/cdefs.h>
__KERNEL_RCSID(0, "$NetBSD$");

#include <sys/param.h>
#include <sys/systm.h>
#include <sys/kernel.h>
#include <sys/device.h>
#include <sys/kmem.h>
#include <sys/callout.h>
#include <sys/mutex.h>
#include <sys/time.h>

#include <dev/usb/usb.h>
#include <dev/usb/usbdi.h>
#include <dev/usb/usbdi_util.h>
#include <dev/usb/usbdevs.h>

#include <dev/wscons/wsconsio.h>
#include <dev/wscons/wsmousevar.h>

#include "uwsp_gesture.h"

#ifdef UWSP_DEBUG
#define DPRINTF(x)	printf x
#else
#define DPRINTF(x)
#endif

enum uwsp_type { UWSP_TYPE1, UWSP_TYPE2, UWSP_TYPE3, UWSP_TYPE4 };

struct uwsp_cfg {
	uint16_t	lo, hi;		/* product id range (ANSI, ISO, JIS are consecutive) */
	enum uwsp_type	type;
	uint8_t		tp_ep;		/* trackpad interrupt endpoint */
	uint8_t		bt_ep;		/* separate button endpoint, 0 if none */
	int		ymin, ymax;	/* y is flipped: y' = ymin + ymax - y */
};

/* Product ids: ANSI/ISO/JIS triples, as in Linux bcm5974. */
static const struct uwsp_cfg uwsp_cfgs[] = {
	{ 0x0223, 0x0225, UWSP_TYPE1, 0x81, 0x84, -172, 5820 },	/* MacBook Air 1,1 */
	{ 0x0230, 0x0232, UWSP_TYPE1, 0x81, 0x84, -172, 4290 },	/* MacBook Pro Penryn */
	{ 0x0236, 0x0238, UWSP_TYPE2, 0x81, 0x84,  -75, 6700 },	/* MacBook 5,1 */
	{ 0x023f, 0x0241, UWSP_TYPE2, 0x81, 0x84, -150, 6600 },	/* MacBook Air 3,2 */
	{ 0x0242, 0x0244, UWSP_TYPE2, 0x81, 0x84, -142, 5234 },	/* MacBook Air 3,1 */
	{ 0x0245, 0x0247, UWSP_TYPE2, 0x81, 0x84,  -55, 6680 },	/* MacBook Pro 8 */
	{ 0x0249, 0x024b, UWSP_TYPE2, 0x81, 0x84, -150, 6600 },	/* MacBook Air 4,1 */
	{ 0x024c, 0x024e, UWSP_TYPE2, 0x81, 0x84, -150, 6600 },	/* MacBook Air 4,2 / 5,x */
	{ 0x0252, 0x0254, UWSP_TYPE2, 0x81, 0x84, -150, 6730 },	/* MacBook Pro 8,2 */
	{ 0x0259, 0x025b, UWSP_TYPE2, 0x81, 0x84, -150, 6730 },	/* MacBook Pro 10,2 */
	{ 0x0262, 0x0264, UWSP_TYPE2, 0x81, 0x84, -150, 6730 },	/* MacBook Pro 10,1 */
	{ 0x0290, 0x0292, UWSP_TYPE3, 0x83, 0,    -150, 6600 },	/* MacBook Air 6,x (2013) */
	{ 0x0272, 0x0274, UWSP_TYPE4, 0x83, 0,    -203, 6803 },	/* MacBook Pro 12,1 (2015) */
	{ 0, 0, 0, 0, 0, 0, 0 }
};

/* Report geometry per type (bytes): header, finger block, offset to the first finger, button. */
static const struct {
	int header, fsize, delta, button;
	int sw_len, sw_val, sw_idx, sw_pos, sw_on;	/* mode switch feature report */
} uwsp_geom[] = {
	[UWSP_TYPE1] = { 13 * 2, 14 * 2, 0, 0,  8, 0x300, 0, 0, 0x1 },
	[UWSP_TYPE2] = { 15 * 2, 14 * 2, 0, 15, 8, 0x300, 0, 0, 0x1 },
	[UWSP_TYPE3] = { 19 * 2, 14 * 2, 0, 23, 0, 0,     0, 0, 0 },	/* no mode switch */
	[UWSP_TYPE4] = { 23 * 2, 15 * 2, 2, 31, 2, 0x302, 2, 1, 0x1 },
};

#define UWSP_MAXLEN	(23 * 2 + 16 * 30 + 8)	/* biggest report: header + 16 fingers */
#define UWSP_PKT_MAX	(UWSP_MAXLEN)

struct uwsp_softc {
	device_t		sc_dev;
	struct usbd_device	*sc_udev;
	struct usbd_interface	*sc_iface;
	const struct uwsp_cfg	*sc_cfg;

	struct usbd_pipe	*sc_tp_pipe;
	struct usbd_pipe	*sc_bt_pipe;
	uint8_t			*sc_tp_buf;
	uint8_t			 sc_bt_buf[8];

	device_t		sc_wsmouse;
	int			sc_enabled;
	int			sc_dying;
	struct usb_task		sc_mode_task;	/* asks for raw data once more */
	struct callout		sc_mode_ch;
	int			sc_mode_last;	/* getticks() of that */

	struct uwsp_state	sc_state;
	unsigned		sc_buttons;	/* last reported mask */
	int			sc_bt_click;	/* separate-button state (TYPE1) */
};

static int	uwsp_match(device_t, cfdata_t, void *);
static void	uwsp_attach(device_t, device_t, void *);
static int	uwsp_detach(device_t, int);
static void	uwsp_childdet(device_t, device_t);

CFATTACH_DECL2_NEW(uwsp, sizeof(struct uwsp_softc), uwsp_match, uwsp_attach,
    uwsp_detach, NULL, NULL, uwsp_childdet);

static bool	uwsp_resume(device_t, const pmf_qual_t *);
static int	uwsp_mode(struct uwsp_softc *, int);
static void	uwsp_mode_again(void *);
static void	uwsp_mode_later(void *);
static int	uwsp_enable(void *);
static void	uwsp_disable(void *);
static int	uwsp_ioctl(void *, u_long, void *, int, struct lwp *);

static const struct wsmouse_accessops uwsp_accessops = {
	uwsp_enable, uwsp_ioctl, uwsp_disable,
};

static const struct uwsp_cfg *
uwsp_lookup(uint16_t product)
{
	const struct uwsp_cfg *c;

	for (c = uwsp_cfgs; c->lo != 0; c++)
		if (product >= c->lo && product <= c->hi)
			return c;
	return NULL;
}

static int
uwsp_match(device_t parent, cfdata_t match, void *aux)
{
	struct usbif_attach_arg *uiaa = aux;
	const struct uwsp_cfg *c;

	if (uiaa->uiaa_vendor != USB_VENDOR_APPLE || (c = uwsp_lookup(uiaa->uiaa_product)) == NULL)
		return UMATCH_NONE;
	/*
	 * Take the interface that carries the trackpad endpoint. That is not the HID mouse
	 * interface: on a MacBook Air 5,x (0x024a) the mouse interface has 0x84 and the raw
	 * finger data comes on 0x81 of interface 1 (HID, protocol 0, 512-byte reports). Linux's
	 * bcm5974 binds the mouse interface but addresses endpoints per device, which NetBSD
	 * does not; matching the mouse interface here left uwsp without its endpoint ("no
	 * interrupt endpoint 0x81") and the trackpad dead.
	 */
	if (usbd_get_endpoint_descriptor(uiaa->uiaa_iface, c->tp_ep) == NULL)
		return UMATCH_NONE;
	return UMATCH_VENDOR_PRODUCT_CONF_IFACE;	/* beats uhidev's generic match */
}

static void
uwsp_attach(device_t parent, device_t self, void *aux)
{
	struct uwsp_softc *sc = device_private(self);
	struct usbif_attach_arg *uiaa = aux;
	struct wsmousedev_attach_args a;
	char *devinfop;

	sc->sc_dev = self;
	sc->sc_udev = uiaa->uiaa_device;
	sc->sc_iface = uiaa->uiaa_iface;
	sc->sc_cfg = uwsp_lookup(uiaa->uiaa_product);

	aprint_naive("\n");
	aprint_normal("\n");
	devinfop = usbd_devinfo_alloc(sc->sc_udev, 0);
	aprint_normal_dev(self, "%s, Wellspring type %d multitouch trackpad\n", devinfop,
	    (int)sc->sc_cfg->type + 1);
	usbd_devinfo_free(devinfop);

	if (usbd_get_endpoint_descriptor(sc->sc_iface, sc->sc_cfg->tp_ep) == NULL) {
		aprint_error_dev(self, "no interrupt endpoint 0x%02x\n", sc->sc_cfg->tp_ep);
		sc->sc_dying = 1;
		return;
	}

	/* S3: without a handler the machine refused to suspend ("without power management
	 * support: uwsp0"). */
	if (!pmf_device_register(self, NULL, uwsp_resume))
		aprint_error_dev(self, "couldn't establish power handler\n");

	usb_init_task(&sc->sc_mode_task, uwsp_mode_again, sc, 0);
	callout_init(&sc->sc_mode_ch, 0);
	callout_setfunc(&sc->sc_mode_ch, uwsp_mode_later, sc);
	uwsp_init(&sc->sc_state);
	a.accessops = &uwsp_accessops;
	a.accesscookie = sc;
	sc->sc_wsmouse = config_found(self, &a, wsmousedevprint, CFARGS_NONE);
	/*
	 * A reader was waiting already, so the pad was switched to raw mode just now, in the middle
	 * of its own attach. Its next interface is set up after this one (idle rate, report
	 * protocol), which puts it back into mouse mode: ask again when that is over.
	 */
	if (sc->sc_enabled)
		callout_schedule(&sc->sc_mode_ch, hz);
}

/*
 * The pad is in mouse mode although it was switched: MacBookPro9,2, whose pad comes late in the
 * boot. Off and on again, as Linux does. In the USB task thread, for a control transfer sleeps.
 */
static void
uwsp_mode_again(void *v)
{
	struct uwsp_softc *sc = v;

	if (sc->sc_dying || !sc->sc_enabled)
		return;
	aprint_verbose_dev(sc->sc_dev, "in mouse mode, asking for raw data again\n");
	(void)uwsp_mode(sc, 0);
	(void)uwsp_mode(sc, 1);
}

static void
uwsp_mode_later(void *v)
{
	struct uwsp_softc *sc = v;

	if (sc->sc_dying || !sc->sc_enabled)
		return;
	sc->sc_mode_last = getticks();
	usb_add_task(sc->sc_udev, &sc->sc_mode_task, USB_TASKQ_DRIVER);
}

/* The pad comes back from S3 in plain mouse mode: ask for raw finger data again. */
static bool
uwsp_resume(device_t self, const pmf_qual_t *qual)
{
	struct uwsp_softc *sc = device_private(self);

	if (sc->sc_enabled && !sc->sc_dying) {
		(void)uwsp_mode(sc, 1);
		uwsp_init(&sc->sc_state);
		sc->sc_buttons = 0;
	}
	return true;
}

static int
uwsp_detach(device_t self, int flags)
{
	struct uwsp_softc *sc = device_private(self);
	int rv = 0;

	if (sc->sc_dying)	/* attach gave up */
		return 0;
	sc->sc_dying = 1;
	pmf_device_deregister(self);
	callout_halt(&sc->sc_mode_ch, NULL);
	usb_rem_task_wait(sc->sc_udev, &sc->sc_mode_task, USB_TASKQ_DRIVER, NULL);
	if (sc->sc_enabled)
		uwsp_disable(sc);
	if (sc->sc_wsmouse != NULL)
		rv = config_detach(sc->sc_wsmouse, flags);
	callout_destroy(&sc->sc_mode_ch);
	return rv;
}

static void
uwsp_childdet(device_t self, device_t child)
{
	struct uwsp_softc *sc = device_private(self);

	if (child == sc->sc_wsmouse)
		sc->sc_wsmouse = NULL;
}

/*
 * Ask for raw finger data (or give the pad back to the mouse protocol). A feature report: read
 * it, set one byte, write it back - the same dance as Linux, wIndex and all.
 */
static int
uwsp_mode(struct uwsp_softc *sc, int on)
{
	const struct uwsp_cfg *c = sc->sc_cfg;
	int len = uwsp_geom[c->type].sw_len;
	usb_device_request_t req;
	uint8_t data[8];
	usbd_status err;

	if (len == 0)
		return 0;	/* TYPE3: always raw */
	memset(data, 0, sizeof(data));

	req.bmRequestType = UT_READ_CLASS_INTERFACE;
	req.bRequest = 1;	/* HID GET_REPORT */
	USETW(req.wValue, uwsp_geom[c->type].sw_val);
	USETW(req.wIndex, uwsp_geom[c->type].sw_idx);
	USETW(req.wLength, len);
	err = usbd_do_request(sc->sc_udev, &req, data);
	if (err) {
		aprint_error_dev(sc->sc_dev, "reading the mode failed: %s\n", usbd_errstr(err));
		return EIO;
	}
	data[uwsp_geom[c->type].sw_pos] = on ? uwsp_geom[c->type].sw_on : (c->type == UWSP_TYPE4 ? 0 : 0x8);

	req.bmRequestType = UT_WRITE_CLASS_INTERFACE;
	req.bRequest = 9;	/* HID SET_REPORT */
	err = usbd_do_request(sc->sc_udev, &req, data);
	if (err) {
		aprint_error_dev(sc->sc_dev, "setting the mode failed: %s\n", usbd_errstr(err));
		return EIO;
	}
	return 0;
}

static inline int16_t
uwsp_le16(const uint8_t *p)
{
	return (int16_t)(p[0] | (p[1] << 8));
}

static void
uwsp_report(struct uwsp_softc *sc, const uint8_t *buf, uint32_t len)
{
	const struct uwsp_cfg *c = sc->sc_cfg;
	const int hdr = uwsp_geom[c->type].header, fsz = uwsp_geom[c->type].fsize;
	const int delta = uwsp_geom[c->type].delta;
	struct uwsp_contact ct[UWSP_MAXC];
	struct uwsp_out o;
	struct timeval tv;
	int n = 0, raw_n, i, click = 0;

	if (len == 2)
		return;		/* a control echo */
	if (len == 8) {		/* a mouse report: the switch to raw data did not last */
		if (uwsp_geom[c->type].sw_len != 0 && getticks() - sc->sc_mode_last > hz)
			uwsp_mode_later(sc);
		return;
	}
	if ((int)len < hdr || (len - hdr) % fsz != 0) {
		DPRINTF(("%s: bad report length %u\n", device_xname(sc->sc_dev), len));
		return;
	}
	raw_n = (len - hdr) / fsz;
	if (raw_n > UWSP_MAXC)
		raw_n = UWSP_MAXC;
	for (i = 0; i < raw_n; i++) {
		const uint8_t *f = buf + hdr + delta + i * fsz;

		if (uwsp_le16(f + 16) == 0)	/* touch_major: no contact in this slot */
			continue;
		ct[n].x = uwsp_le16(f + 2);
		ct[n].y = c->ymin + c->ymax - uwsp_le16(f + 4);
		n++;
	}
	if (c->type == UWSP_TYPE1)
		click = sc->sc_bt_click;
	else if (uwsp_geom[c->type].button < (int)len)
		click = buf[uwsp_geom[c->type].button] != 0;

	getmicrouptime(&tv);
	if (!uwsp_frame(&sc->sc_state, ct, n, click, (uint32_t)(tv.tv_sec * 1000 + tv.tv_usec / 1000), &o)
	    && o.buttons == sc->sc_buttons)
		return;
	if (sc->sc_wsmouse == NULL)
		return;

	wsmouse_input(sc->sc_wsmouse, o.buttons, o.dx, o.dy, o.dz, o.dw, WSMOUSE_INPUT_DELTA);
	sc->sc_buttons = o.buttons;
	if (o.pulses) {
		/* One-shot buttons: down, then up, on top of whatever is held. */
		wsmouse_input(sc->sc_wsmouse, o.buttons | o.pulses, 0, 0, 0, 0, WSMOUSE_INPUT_DELTA);
		wsmouse_input(sc->sc_wsmouse, o.buttons, 0, 0, 0, 0, WSMOUSE_INPUT_DELTA);
	}
}

static void
uwsp_tp_intr(struct usbd_xfer *xfer, void *priv, usbd_status status)
{
	struct uwsp_softc *sc = priv;
	uint32_t cc;

	if (status == USBD_CANCELLED || sc->sc_dying)
		return;
	if (status != USBD_NORMAL_COMPLETION) {
		if (status == USBD_STALLED)
			usbd_clear_endpoint_stall_async(sc->sc_tp_pipe);
		return;
	}
	usbd_get_xfer_status(xfer, NULL, NULL, &cc, NULL);
	uwsp_report(sc, sc->sc_tp_buf, cc);
}

/* TYPE1: the physical button comes on its own endpoint, 4 bytes (unknown, button, rel x, rel y). */
static void
uwsp_bt_intr(struct usbd_xfer *xfer, void *priv, usbd_status status)
{
	struct uwsp_softc *sc = priv;
	uint32_t cc;

	if (status == USBD_CANCELLED || sc->sc_dying)
		return;
	if (status != USBD_NORMAL_COMPLETION) {
		if (status == USBD_STALLED)
			usbd_clear_endpoint_stall_async(sc->sc_bt_pipe);
		return;
	}
	usbd_get_xfer_status(xfer, NULL, NULL, &cc, NULL);
	if (cc == 4)
		sc->sc_bt_click = sc->sc_bt_buf[1] != 0;
}

/* The interface of this device that has endpoint `ep` (the TYPE1 button is on another one). */
static struct usbd_interface *
uwsp_ep_iface(struct uwsp_softc *sc, uint8_t ep)
{
	usb_config_descriptor_t *cd = usbd_get_config_descriptor(sc->sc_udev);
	struct usbd_interface *ifc;
	int i;

	if (usbd_get_endpoint_descriptor(sc->sc_iface, ep) != NULL)
		return sc->sc_iface;
	for (i = 0; cd != NULL && i < cd->bNumInterface; i++)
		if (usbd_device2interface_handle(sc->sc_udev, i, &ifc) == USBD_NORMAL_COMPLETION &&
		    usbd_get_endpoint_descriptor(ifc, ep) != NULL)
			return ifc;
	return NULL;
}

static int
uwsp_enable(void *v)
{
	struct uwsp_softc *sc = v;
	const struct uwsp_cfg *c = sc->sc_cfg;
	usbd_status err;

	if (sc->sc_dying)
		return EIO;
	if (sc->sc_enabled)
		return EBUSY;

	if (uwsp_mode(sc, 1) != 0)
		return EIO;
	uwsp_init(&sc->sc_state);
	sc->sc_buttons = 0;
	sc->sc_bt_click = 0;
	sc->sc_tp_buf = kmem_alloc(UWSP_PKT_MAX, KM_SLEEP);

	if (c->bt_ep != 0 && c->type == UWSP_TYPE1 && uwsp_ep_iface(sc, c->bt_ep) != NULL) {
		err = usbd_open_pipe_intr(uwsp_ep_iface(sc, c->bt_ep), c->bt_ep, USBD_SHORT_XFER_OK, &sc->sc_bt_pipe, sc,
		    sc->sc_bt_buf, sizeof(sc->sc_bt_buf), uwsp_bt_intr, USBD_DEFAULT_INTERVAL);
		if (err)
			aprint_error_dev(sc->sc_dev, "button pipe: %s\n", usbd_errstr(err));
	}
	err = usbd_open_pipe_intr(sc->sc_iface, c->tp_ep, USBD_SHORT_XFER_OK, &sc->sc_tp_pipe, sc,
	    sc->sc_tp_buf, UWSP_PKT_MAX, uwsp_tp_intr, USBD_DEFAULT_INTERVAL);
	if (err) {
		aprint_error_dev(sc->sc_dev, "trackpad pipe: %s\n", usbd_errstr(err));
		kmem_free(sc->sc_tp_buf, UWSP_PKT_MAX);
		sc->sc_tp_buf = NULL;
		(void)uwsp_mode(sc, 0);
		return EIO;
	}
	sc->sc_enabled = 1;
	return 0;
}

static void
uwsp_disable(void *v)
{
	struct uwsp_softc *sc = v;

	if (!sc->sc_enabled)
		return;
	sc->sc_enabled = 0;
	callout_stop(&sc->sc_mode_ch);
	if (sc->sc_tp_pipe != NULL) {
		usbd_abort_pipe(sc->sc_tp_pipe);
		usbd_close_pipe(sc->sc_tp_pipe);
		sc->sc_tp_pipe = NULL;
	}
	if (sc->sc_bt_pipe != NULL) {
		usbd_abort_pipe(sc->sc_bt_pipe);
		usbd_close_pipe(sc->sc_bt_pipe);
		sc->sc_bt_pipe = NULL;
	}
	if (sc->sc_tp_buf != NULL) {
		kmem_free(sc->sc_tp_buf, UWSP_PKT_MAX);
		sc->sc_tp_buf = NULL;
	}
	if (!sc->sc_dying)
		(void)uwsp_mode(sc, 0);
}

static int
uwsp_ioctl(void *v, u_long cmd, void *data, int flag, struct lwp *l)
{
	switch (cmd) {
	case WSMOUSEIO_GTYPE:
		*(u_int *)data = WSMOUSE_TYPE_USB;
		return 0;
	}
	return EPASSTHROUGH;
}

#!/bin/bash
# Generate the MRS kernel config from GENERIC, validate it, build it, strip it.
# Runs on the build machine inside `netbsd-kernel-build` with the mrs-netbsd-storm
# volume at /work (see ../build.sh).
set -euo pipefail
MACHINE=${MACHINE:-amd64}
SRC=/work/src
if [ "$MACHINE" = amd64 ]; then TOOLS=/work/tools; OBJ=/work/obj; else TOOLS=/work/tools-$MACHINE; OBJ=/work/obj-$MACHINE; fi
CONF=${CONF:-MRS}
IN=/in; OUT=/out
JOBS=${JOBS:-4}    # 12 races in nbmkdep on the nouveau files
say() { echo "==> $*"; }

CONFDIR=$SRC/sys/arch/$MACHINE/conf
# out-of-tree drivers that live in this repo (idempotent)
. "$IN/driver/netbsd-uwsp/install-tree.sh" && SRC=$SRC IN=$IN install_uwsp_tree
. "$IN/driver/netbsd-fthd/install-tree.sh" && SRC=$SRC IN=$IN install_fthd_tree
# The Broadcom WiFi driver too, from this checkout: the tree's copy was only refreshed by the
# driver devloop, and an image once shipped a weeks-old bwn because of it.
[ -f "$IN/driver/bwn/install-tree.sh" ] || { echo "driver/bwn is empty: run git submodule update --init, then sync again" >&2; exit 1; }
. "$IN/driver/bwn/install-tree.sh" && SRC=$SRC BWN_SRC=$IN/driver/bwn install_bwn_tree
# Boot timing (x86): hw.mrs.boottrace and hw.mrs.mark, and the recorder behind the drivers'
# bwn_boot_mark() hook (kernel/mrs_boottrace.c).
# And the watchdog for device detection (kernel/mrs_bootwdog.c).
cp "$IN/image/netbsd/storm/kernel/mrs_boottrace.c" "$IN/image/netbsd/storm/kernel/mrs_bootwdog.c" "$SRC/sys/arch/x86/x86/"
X86F=$SRC/sys/arch/x86/conf/files.x86
sed -i '/^# BEGIN mrs$/,/^# END mrs$/d' "$X86F"
printf '# BEGIN mrs\nfile\tarch/x86/x86/mrs_boottrace.c\nfile\tarch/x86/x86/mrs_bootwdog.c\n# END mrs\n' >> "$X86F"
# The MacBookAir7,2 battery: with acpibat disabled below, the SBS battery is read
# directly over the EC-embedded SMBus host (driver/netbsd-sbs), attached at the
# firmware's ACPI0002 node.
. "$IN/driver/netbsd-sbs/install-tree.sh" && SRC=$SRC SBS_SRC=$IN/driver/netbsd-sbs install_sbs_tree
# PowerPC booted from a USB stick: device_register() walks the Open Firmware boot path
# (/pci@f2000000/usb@1b/disk@1) through the autoconf tree, but uhub/umass have no OF nodes, so
# the boot device stayed <unknown> and the kernel stopped at "root device:" (iBook G4). Take the
# first disk behind umass when the boot path goes through a USB controller. (idempotent)
OFWA=$SRC/sys/arch/powerpc/oea/ofw_autoconf.c
grep -q MRS_USB_BOOT "$OFWA" || python3 - "$OFWA" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
anchor = "\tif (booted_device)\n\t\treturn;\n"
assert s.count(anchor) == 1, "ofw_autoconf.c changed: no unique 'if (booted_device) return;'"
s = s.replace(anchor, anchor + """\t/* MRS_USB_BOOT: no OF nodes below a USB controller; the first umass disk is the stick */
\tif (strstr(cbootpath, "/usb@") != NULL && device_is_a(dev, "sd") &&
\t    device_is_a(device_parent(device_parent(dev)), "umass")) {
\t\tbooted_device = dev;
\t\tbooted_partition = 0;
\t\treturn;
\t}
""")
open(p, "w").write(s)
print("ofw_autoconf.c: USB boot device patch applied")
PY
# wi(4): a net80211 scan request (ifconfig list scan, wpa_supplicant) never completed; the
# firmware's scan table goes to ic_scan now (driver/netbsd-wi/patch-wi.py, idempotent).
python3 "$IN/driver/netbsd-wi/patch-wi.py" "$SRC/sys/dev/ic/wi.c"
# gffb(4): WSDISPLAYIO_SVIDEO cuts the iMac G4's LCD backlight through the GPU, so mrsd's
# standby blanking turns the panel off instead of drawing black (driver/netbsd-gffb/patch-gffb.py).
python3 "$IN/driver/netbsd-gffb/patch-gffb.py" "$SRC/sys/dev/pci/gffb.c"
# gem(4): on 10/100 chips the transmitter started before its FIFO held the whole packet. On a busy
# iMac G4 it ran dry in the middle of one and hung until the watchdog's reset ("device timeout", 5 s
# without network). 0x4ff, as gemreg.h asks for, is more than the FIFO: only whole packets start. (idempotent)
python3 - "$SRC/sys/dev/ic/gem.c" <<'PY'
import sys
p = sys.argv[1]; s = open(p).read()
old = "(((sc->sc_flags & GEM_GIGABIT ? 0x4FF : 0x100) << 10) &"
new = "((0x4FF << 10) &"
if new not in s:
    assert s.count(old) == 1, "gem.c changed: no unique TX FIFO threshold"
    open(p, "w").write(s.replace(old, new))
    print("gem.c: TX FIFO threshold patch applied")
PY
# MCFG off on NVIDIA chipsets (x86): the MacBook7,1 (MCP89) hangs in acpimcfg_map_bus()'s
# extended-config probe after 00:0a.0 (ECAM decodes, the chipset's devices have no extended
# space, and one read never completes). On an NVIDIA host bridge, or when ECAM doesn't return the
# host bridge's ID that port I/O returns, MCFG isn't used (config space stays 256 bytes).
# The MRS_ECAM_CHECK block is replaced on every build (the source tree persists).
python3 - "$SRC/sys/dev/acpi/acpi_mcfg.c" <<'PY'
import re, sys
p = sys.argv[1]; s = open(p).read()
a = '\taprint_debug("\\n");\n\n\t/* Probe extended configuration space of all devices. */\n'
s = re.sub(r'\t/\* MRS_ECAM_CHECK.*?(?=' + re.escape(a) + ')', '', s, flags=re.S)
assert s.count(a) == 1, "acpi_mcfg.c changed: no unique probe anchor"
s = s.replace(a, """\t/* MRS_ECAM_CHECK: NVIDIA MCP79/89 hang in the probe below; skip a dead window too */
\tif (bus == 0) {
\t\tpcireg_t pio = pci_conf_read(pc, pci_make_tag(pc, 0, 0, 0), PCI_ID_REG);
\t\tpcireg_t ecam = PCI_VENDOR(pio) == PCI_VENDOR_NVIDIA ? 0 :
\t\t    mcfg_ops->ao_read(seg->ms_bst, mb->bsh[0][0], PCI_ID_REG);
\t\tif (ecam != pio) {
\t\t\taprint_normal_dev(acpi_sc->sc_dev, "MCFG: %s (host bridge 0x%08x, "
\t\t\t    "ECAM 0x%08x), not used\\n", PCI_VENDOR(pio) == PCI_VENDOR_NVIDIA ?
\t\t\t    "NVIDIA chipset" : "ECAM does not decode", pio, ecam);
\t\t\tbus_space_unmap(seg->ms_bst, bsh, ACPIMCFG_SIZE_PER_BUS);
\t\t\tmemset(mb->bsh, 0, sizeof(mb->bsh));
\t\t\tmcfg_inited = false;
\t\t\treturn ENXIO;
\t\t}
\t}
""" + a, 1)
open(p, "w").write(s)
print(p, ": MCFG check applied")
PY
# Boot timing (x86): TSC reads at the kernel's early steps, which hw.mrs.boottrace shows next to
# the loader's and the driver's marks. mrs_kmark() in init_main.c, called there and from amd64's
# init_x86_64(). Applied once (the source tree persists).
python3 - "$SRC/sys" <<'PY'
import sys
d = sys.argv[1]
def patch(path, pairs):
    s = open(path).read()
    if "mrs_kmark" in s:
        return
    for a, b in pairs:
        assert s.count(a) == 1, (path, a)
        s = s.replace(a, b, 1)
    open(path, "w").write(s)
    print(path, ": boot marks applied")
mk = lambda l: '\tmrs_kmark("kernel: ' + l + '");\n'
patch(d + "/kern/init_main.c", [
    ("#include <sys/userconf.h>\n", "#include <sys/userconf.h>\n"
     "#if defined(__x86_64__) || defined(__i386__)\n#include <machine/cpufunc.h>\n#endif\n"
     "/* MRS boot timing: TSC at early boot steps (hw.mrs.boottrace) */\n"
     "uint64_t mrs_kmark_tsc[24];\nconst char *mrs_kmark_lbl[24];\nint mrs_kmark_n;\n"
     "void mrs_kmark(const char *);\nvoid\nmrs_kmark(const char *l)\n{\n"
     "#if defined(__x86_64__) || defined(__i386__)\n"
     "\tif (mrs_kmark_n < 24) {\n\t\tmrs_kmark_lbl[mrs_kmark_n] = l;\n"
     "\t\tmrs_kmark_tsc[mrs_kmark_n++] = rdtsc();\n\t}\n#endif\n}\n"),
    ("\tconsinit();\n#ifdef CNMAGIC\n", mk("main()") + "\tconsinit();\n#ifdef CNMAGIC\n"),
    ("\tinittimecounter();\n", mk("timecounter init") + "\tinittimecounter();\n"),
    ("\tconfigure();\n#ifdef __HAVE_LEGACY_INTRCNT\n", mk("autoconf start") + "\tconfigure();\n" + mk("autoconf done, waiting for devices") + "#ifdef __HAVE_LEGACY_INTRCNT\n"),
    ("\tconfigure2();\n", "\tconfigure2();\n" + mk("devices settled, root device known")),
    ("\tmountroothook_destroy();\n", "\tmountroothook_destroy();\n" + mk("root mounted")),
    ("\tconfig_finalize_mountroot();\n", mk("waiting for mountroot threads") + "\tconfig_finalize_mountroot();\n" + mk("init released")),
])
patch(d + "/arch/amd64/amd64/machdep.c", [
    ("\textern void consinit(void);\n\tstruct region_descriptor region;\n",
     "\textern void consinit(void);\n\textern void mrs_kmark(const char *);\n\tstruct region_descriptor region;\n"),
    ("\tpat_init(&cpu_info_primary);\n\n\tconsinit();\t/* XXX SHOULD NOT BE DONE HERE */\n",
     mk("init_x86_64 (CPU probed)") + "\tpat_init(&cpu_info_primary);\n\n\tconsinit();\t/* XXX SHOULD NOT BE DONE HERE */\n" + mk("console up")),
    ("\tpmap_bootstrap(VM_MIN_KERNEL_ADDRESS);\n", "\tpmap_bootstrap(VM_MIN_KERNEL_ADDRESS);\n" + mk("pmap bootstrap done")),
    ("\tx86_rndseed();\n", "\tx86_rndseed();\n" + mk("rndseed done")),
    ("\tinit_x86_vm(avail_start);\n", "\tinit_x86_vm(avail_start);\n" + mk("physical memory loaded")),
])
PY
# Root mount without waiting for every device (x86). config_finalize() waits until nothing is
# pending - every USB device, the Bluetooth hub, the card reader - before root is even chosen:
# 3.1 s on the MacBookAir7,2 with the stick there after 0.6 s of it. When the loader names root
# by wedge (NAME=..., the Apple stick), stop waiting once that wedge exists; the rest keeps
# attaching in its own threads. Any other root spec (MBR images, sd0a) waits as before.
python3 - "$SRC/sys" <<'PY'
import sys
d = sys.argv[1]
def patch(path, marker, pairs):
    s = open(path).read()
    if marker in s:
        return
    for a, b in pairs:
        assert s.count(a) == 1, (path, a)
        s = s.replace(a, b, 1)
    open(path, "w").write(s)
    print(path, ": root wait applied")
# Present is not enough: until the disk's wedge discovery lets go of it, opening the wedge fails
# with EBUSY ("vfs_mountroot: can't open root device"). Ready means a test open succeeds.
MRS_ROOT_READY = ("#include <sys/conf.h>\n#include <sys/vnode.h>\n#include <sys/kauth.h>\n"
    "static bool\nmrs_root_ready(const char *wname)\n{\n\tdevice_t dv;\n\tstruct vnode *vp;\n"
    "\tdevmajor_t bmaj;\n\tint error;\n\n"
    "\tif ((dv = dkwedge_find_by_wname(wname)) == NULL)\n\t\treturn false;\n"
    "\tif ((bmaj = devsw_name2blk(\"dk\", NULL, 0)) == NODEVMAJOR ||\n"
    "\t    bdevvp(makedev(bmaj, device_unit(dv)), &vp) != 0)\n\t\treturn true;\n"
    "\tvn_lock(vp, LK_EXCLUSIVE | LK_RETRY);\n\terror = VOP_OPEN(vp, FREAD, FSCRED);\n"
    "\tif (error == 0)\n\t\tVOP_CLOSE(vp, FREAD, FSCRED);\n\tVOP_UNLOCK(vp);\n\tvrele(vp);\n"
    "\treturn error != EBUSY;\n}\n#endif\n")
patch(d + "/kern/subr_autoconf.c", "mrs_root_ready", [
    ("#include <machine/limits.h>\n", "#include <machine/limits.h>\n"
     "#if defined(__x86_64__) || defined(__i386__)\n#include <machine/bootinfo.h>\n"
     "void mrs_kmark(const char *);\n"
     "/* MRS: the root the loader names by wedge (NAME=...), or NULL for any other root spec */\n"
     "static const char *\nmrs_root_wname(void)\n{\n"
     "\tconst struct btinfo_rootdevice *biv = lookup_bootinfo(BTINFO_ROOTDEVICE);\n\n"
     "\tif (biv == NULL || strncmp(biv->devname, \"NAME=\", 5) != 0)\n\t\treturn NULL;\n"
     "\treturn biv->devname + 5;\n}\n\n"
     + MRS_ROOT_READY),
    ("\tmutex_enter(&config_misc_lock);\n\twhile (!TAILQ_EMPTY(&config_pending)) {\n\t\tconst unsigned t1 = getticks();\n",
     "#if defined(__x86_64__) || defined(__i386__)\n"
     "\tconst char *mrs_wname = mrs_root_wname();\n#endif\n"
     "\tmutex_enter(&config_misc_lock);\n\twhile (!TAILQ_EMPTY(&config_pending)) {\n\t\tconst unsigned t1 = getticks();\n"
     "#if defined(__x86_64__) || defined(__i386__)\n"
     "\t\tif (mrs_wname != NULL) {\n\t\t\tbool ready;\n\n"
     "\t\t\tmutex_exit(&config_misc_lock);\n\t\t\tready = mrs_root_ready(mrs_wname);\n"
     "\t\t\tmutex_enter(&config_misc_lock);\n\t\t\tif (ready) {\n"
     "\t\t\t\tmrs_kmark(\"kernel: root wedge present, not waiting for the rest\");\n"
     "\t\t\t\tbreak;\n\t\t\t}\n\t\t}\n#endif\n"),
    ("\t\t(void)cv_timedwait(&config_misc_cv, &config_misc_lock,\n\t\t    mstohz(1000));\n",
     "\t\t(void)cv_timedwait(&config_misc_cv, &config_misc_lock,\n"
     "#if defined(__x86_64__) || defined(__i386__)\n"
     "\t\t    mstohz(mrs_wname != NULL ? 20 : 1000));\n#else\n\t\t    mstohz(1000));\n#endif\n"),
])
# Don't test-open the wedge while its disk is still attaching: dkopen() holds the parent's
# dk_rawlock while bdev_open(parent) sleeps in device_lookup_acquire() until the parent's attach
# returns, and that attach (dkwedge_discover -> dkwedge_read) needs dk_rawlock: deadlock, root
# never mounts (MacBook7,1, where the APM scan was still running at the first 20 ms poll).
patch(d + "/kern/subr_autoconf.c", "mrs_disk_attaching", [
    ("static bool\nmrs_root_ready(const char *wname)\n{\n",
     "static bool mrs_disk_attaching(void);\n"
     "static bool\nmrs_root_ready(const char *wname)\n{\n"
     "\tif (mrs_disk_attaching())\n\t\treturn false;\n"),
    ("static kcondvar_t config_misc_cv;\n",
     "static kcondvar_t config_misc_cv;\n"
     "#if defined(__x86_64__) || defined(__i386__)\n"
     "/* MRS: is any disk (the root wedge's parent among them) still in its attach function? */\n"
     "static bool\nmrs_disk_attaching(void)\n{\n\tdevice_t dv;\n\tbool busy = false;\n\n"
     "\tmutex_enter(&config_misc_lock);\n\tmutex_enter(&alldevs_lock);\n"
     "\tTAILQ_FOREACH(dv, &alldevs, dv_list) {\n"
     "\t\tif (dv->dv_attaching != NULL && device_class(dv) == DV_DISK) {\n"
     "\t\t\tbusy = true;\n\t\t\tbreak;\n\t\t}\n\t}\n"
     "\tmutex_exit(&alldevs_lock);\n\tmutex_exit(&config_misc_lock);\n\treturn busy;\n}\n#endif\n"),
])
# A root found that early can still be held open by the disk's wedge discovery: k75 got EBUSY
# from vfs_mountroot and stopped at the root device prompt. Retry for up to 5 s first.
# Boot noise on Macs. dkwedge_apple reads the driver descriptor's sbBlkCount (the disk's size in
# blocks) as a count of partition map entries and "clamps" it with an autoconfiguration error on
# every APM stick; the loop stops at the first entry without a signature anyway, so stay quiet.
patch(d + "/dev/dkwedge/dkwedge_apple.c", "MRS: sbBlkCount", [
    ("\t\taprint_error(\"%s: WARNING: clamping number of blocks to \"\n\t\t    \"512 (was %u)\\n\", pdk->dk_name, blockcount);\n",
     "\t\t/* MRS: sbBlkCount is the disk's size, not an entry count */\n"
     "\t\tDPRINTF(\"%s: clamping number of blocks to 512 (was %u)\\n\",\n\t\t    pdk->dk_name, blockcount);\n"),
])
# Apple machines have no PC CMOS diagnostic byte: it reads 0xff, which is not "every check failed".
patch(d + "/arch/x86/isa/clock.c", "MRS: no diagnostic byte", [
    ("\tif ((s = mc146818_read(NULL, NVRAM_DIAG)) != 0) { /* XXX softc */\n",
     "\t/* MRS: no diagnostic byte (Apple) reads 0xff */\n"
     "\tif ((s = mc146818_read(NULL, NVRAM_DIAG)) != 0 && s != 0xff) { /* XXX softc */\n"),
])
# Restart noise. umass_detach marks the stick dying and aborts its pipes before detaching the
# disk under it, so on an orderly shutdown the disk's last cache flush fails ("generic HBA error",
# "cache synchronization failed"). With DETACH_SHUTDOWN the stick is still there: detach the disk
# first, while the pipes work (umass_childdet clears sc_child, so the later check finds nothing).
patch(d + "/dev/usb/umass.c", "MRS: shutdown", [
    ("\tmutex_enter(&sc->sc_lock);\n\tsc->sc_dying = true;\n\tmutex_exit(&sc->sc_lock);\n\n\tpmf_device_deregister(self);\n",
     "\t/* MRS: shutdown - the disk first, while its cache flush can still get through */\n"
     "\tif ((flags & DETACH_SHUTDOWN) && sc->bus != NULL && sc->bus->sc_child != NULL &&\n"
     "\t    (rv = config_detach(sc->bus->sc_child, flags)) != 0)\n\t\treturn rv;\n\n"
     "\tmutex_enter(&sc->sc_lock);\n\tsc->sc_dying = true;\n\tmutex_exit(&sc->sc_lock);\n\n\tpmf_device_deregister(self);\n"),
])
# axen's MII status change runs from the shutdown hooks, after the USB side has stopped answering:
# not an error then.
patch(d + "/dev/usb/if_axen.c", "MRS: shutting down", [
    ("\tif (err)\n\t\taprint_error_dev(un->un_dev, \"media change failed\\n\");\n",
     "\tif (err && !usbnet_isdying(un) && !doing_shutdown)\t/* MRS: shutting down */\n"
     "\t\taprint_error_dev(un->un_dev, \"media change failed\\n\");\n"),
])
# No 8042 at all (every Intel Mac): its status port reads 0xff. Say nothing instead of
# "pckbc: cmd word write error" when the console keyboard probe finds no controller.
patch(d + "/dev/ic/pckbc.c", "MRS: no 8042", [
    ("\t/* flush */\n\t(void) pckbc_poll_data1(&pckbc_consdata, PCKBC_KBD_SLOT);\n",
     "\t/* MRS: no 8042 (Intel Macs): the status port floats at 0xff */\n"
     "\tif (bus_space_read_1(iot, ioh_c, 0) == 0xff) {\n\t\tres = ENXIO;\n\t\tgoto out;\n\t}\n\n"
     "\t/* flush */\n\t(void) pckbc_poll_data1(&pckbc_consdata, PCKBC_KBD_SLOT);\n"),
])
# net80211 raises the link at RUN, before the WPA handshake. dhcpcd sent its first request then,
# lost it, and kept that retry timer (3.5-4 s) through bwn's down/up at the key. A driver that
# raises the link itself at the pairwise key (bwn) sets IEEE80211_FEXT_LINKKEY and net80211 leaves
# a WPA station's link down at RUN. Other drivers are unaffected.
patch(d + "/net80211/ieee80211_var.h", "IEEE80211_FEXT_LINKKEY", [
    ("#define	IEEE80211_FEXT_PROBECHAN 0x00020000	/* CONF: probe passive channel*/\n",
     "#define	IEEE80211_FEXT_PROBECHAN 0x00020000	/* CONF: probe passive channel*/\n"
     "#define	IEEE80211_FEXT_LINKKEY	0x40000000	/* CONF: driver raises a WPA STA's link at the key */\n"),
])
patch(d + "/net80211/ieee80211_netbsd.c", "IEEE80211_FEXT_LINKKEY", [
    ("\t\tif_link_state_change(ifp, LINK_STATE_UP);\n",
     "\t\tif (!(ic->ic_opmode == IEEE80211_M_STA &&\n\t\t    (ic->ic_flags & IEEE80211_F_PRIVACY) &&\n"
     "\t\t    (ic->ic_flags_ext & IEEE80211_FEXT_LINKKEY)))\n"
     "\t\t\tif_link_state_change(ifp, LINK_STATE_UP);\n"),
])
# No SYNCHRONIZE CACHE to disks on USB mass storage (Linux's usb-storage does not send it to
# sticks either). This stick never completes one: every reboot printed "generic HBA error" /
# "cache synchronization failed", from the flush at last close (the boot wedge's detach closes
# the disk) and from sd_shutdown, and once the flush waited normally the reboot sat out the
# SCSI timeout. The file systems are unmounted by then and sticks keep no volatile write cache.
# PQUIRK_NOSYNCCACHE makes sd_flush a no-op, on every path. Other disks are unchanged.
patch(d + "/dev/scsipi/sd.c", "MRS: no SYNCHRONIZE CACHE", [
    ("\tif (sd->type == T_SIMPLE_DIRECT) {\n\t\tperiph->periph_quirks |= PQUIRK_ONLYBIG;\n"
     "\t\tperiph->periph_quirks |= PQUIRK_NOBIGMODESENSE;\n\t}\n",
     "\tif (sd->type == T_SIMPLE_DIRECT) {\n\t\tperiph->periph_quirks |= PQUIRK_ONLYBIG;\n"
     "\t\tperiph->periph_quirks |= PQUIRK_NOBIGMODESENSE;\n\t}\n"
     "\t/* MRS: no SYNCHRONIZE CACHE to USB sticks (see kernel/build.sh) */\n"
     "\tif (device_is_a(device_parent(parent), \"umass\"))\n"
     "\t\tperiph->periph_quirks |= PQUIRK_NOSYNCCACHE;\n"),
])
# Wait/wound mutexes (the graphics drivers' modeset and buffer locks). A thread that locks one it
# already holds must get EALREADY, but with a waiter without a context queued (state WANTOWN) it
# went to sleep on itself: mrsd's DRM calls against the kernel's own modeset (hotplug poll, console
# mode) froze the MacBookAir5,1's screen at boot, twice on 2026-12-22. And unlocking from OWNED or
# WANTOWN left waiters with a context asleep: they only wake when the lock is handed to them.
WW = d + "/external/bsd/drm2/linux/linux_ww_mutex.c"
s = open(WW).read()
if "MRS: ours already" not in s:
    i = s.index("\nww_mutex_lock(struct ww_mutex *mutex, struct ww_acquire_ctx *ctx)\n")
    head, body = s[:i], s[i:]
    a = "\tcase WW_WANTOWN:\n\t\tww_mutex_state_wait(mutex, WW_WANTOWN);\n"
    b = "\tcase WW_WANTOWN:\n\t\tret = ww_mutex_state_wait_sig(mutex, WW_WANTOWN);\n"
    own = ("\tcase WW_WANTOWN:\n\t\tif (mutex->wwm_u.ctx == ctx) {\t/* MRS: ours already */\n"
           "\t\t\tret = -EALREADY;\n\t\t\tgoto out_unlock;\n\t\t}\n")
    # The first of each: the _slow variants, further down, never hold the lock already.
    assert body.count(a) == 2 and body.count(b) == 2, (WW, body.count(a), body.count(b))
    body = body.replace(a, own + a.split("\n", 1)[1], 1).replace(b, own + b.split("\n", 1)[1], 1)
    grant = ("\t\tif ((ctx = RB_TREE_MIN(&mutex->wwm_waiters)) != NULL) {\t/* MRS: hand it over */\n"
             "\t\t\tmutex->wwm_state = WW_CTX;\n\t\t\tmutex->wwm_u.ctx = ctx;\n"
             "\t\t} else {\n\t\t\tmutex->wwm_state = WW_UNLOCKED;\n\t\t}\n")
    for c in ("\t\tmutex->wwm_u.owner = NULL;\n\t\tmutex->wwm_state = WW_UNLOCKED;\n",
              "\t\t/* Let the non-context lockers fight over it.  */\n\t\tmutex->wwm_state = WW_UNLOCKED;\n"):
        assert body.count(c) == 1, (WW, c)
        body = body.replace(c, c.rsplit("\t\tmutex->wwm_state", 1)[0] + grant)
    open(WW, "w").write(head + body)
    print(WW, ": self-lock and wake-up fixed")

# Sound on Macs: the amplifiers behind the Cirrus codecs are switched by codec GPIOs, which hdafg
# leaves alone ("notyet"), so the built-in speakers stayed silent. Pins from Linux's patch_cirrus.c:
# CS4206 GPIO1 headphones + GPIO3 speakers, CS4208 GPIO0. Muting by jack stays with the pin widgets.
patch(d + "/dev/hdaudio/hdafg.c", "MRS: Mac amplifiers", [
    ("""#endif

	if (commitgpio) {
""", """#endif
	/* MRS: Mac amplifiers */
	if (sc->sc_vendor == HDAUDIO_VENDOR_CIRRUS &&
	    (sc->sc_product == 0x4206 || sc->sc_product == 0x4208)) {
		commitgpio = 1;
		gdata = gmask = gdir = sc->sc_product == 0x4206 ? 0x0a : 0x01;
	}

	if (commitgpio) {
"""),
])

# The BCM4360 (bwn) never comes back from D3hot: drvctl -S/-Q froze the machine inside
# pci_child_resume, before bwn's own resume ran (the D0 write, then config reads the root
# port retries for ever). Leave it in D0; S3 cuts its power anyway, and bwn's resume powers
# it up from scratch.
patch(d + "/dev/pci/pci.c", "MRS: no D3hot for the BCM4360", [
    ("\tif (PCI_CLASS(priv->p_class) == PCI_CLASS_DISPLAY)\n\t\treturn true; /* XXX */\n",
     "\tif (PCI_CLASS(priv->p_class) == PCI_CLASS_DISPLAY)\n\t\treturn true; /* XXX */\n"
     "\t/* MRS: no D3hot for the BCM4360 (see kernel/build.sh) */\n"
     "\tif (pci_conf_read(priv->p_pc, priv->p_tag, PCI_ID_REG) == 0x43a014e4)\n"
     "\t\treturn true;\n"),
])
# S3 on the MacBookAir7,2: the internal SD card reader (bus 0 port 3) drops off the bus while
# asleep and never reaches U0, and that one timeout aborted the whole xhci resume - every later
# port (all of bus 1, where the root stick is) stayed in U3 and no endpoint was restarted: root
# I/O errors and "axen0: watchdog timeout / endpoint 0x3 failed to stop" for ever. Log the dead
# port and go on; uhub sees it disconnected and detaches what was there.
patch(d + "/dev/usb/xhci.c", "MRS: a port that does not resume", [
    ("\t\t\t\t    \"resume timeout on bus %zu port %zu\\n\",\n\t\t\t\t    bn, i);\n\t\t\t\tgoto out;\n",
     "\t\t\t\t    \"resume timeout on bus %zu port %zu\\n\",\n\t\t\t\t    bn, i);\n"
     "\t\t\t\t/* MRS: a port that does not resume (see kernel/build.sh) */\n"
     "\t\t\t\tcontinue;\n"),
])
# S3 on amd64 never restored the MTRRs: acpi_wakeup.c includes opt_mtrr.h only on i386, so its
# `#ifdef MTRR` mtrr_commit() at the end of resume compiled to nothing. The MacBookAir7,2
# firmware wakes with its own MTRRs (default UC, write-back only below 2.2 GB), so the other
# ~6 GB of RAM ran uncached after every wake: everything ~250x slower, the kernel included.
patch(d + "/arch/x86/acpi/acpi_wakeup.c", "MRS: MTRRs on amd64", [
    ("#ifdef __i386__\n#include \"opt_mtrr.h\"\n#endif\n",
     "/* MRS: MTRRs on amd64 too (see kernel/build.sh) */\n#include \"opt_mtrr.h\"\n"),
])
# cpu_attach's pat_init(ci) runs on the boot CPU for every CPU, so only cpu0 got NetBSD's PAT
# (write-combining in place of write-through); the others kept the power-on PAT until a resume
# set it, and a write-combined mapping (the framebuffer) was write-through on them. Each CPU
# sets its own as it starts (cpu_probe fills in the feature bit pat_init checks).
patch(d + "/arch/x86/x86/cpu.c", "MRS: PAT on every CPU", [
    ("\tcpu_init_msrs(ci, true);\n\n\tcpu_probe(ci);\n",
     "\tcpu_init_msrs(ci, true);\n\n\tcpu_probe(ci);\n"
     "\tpat_init(ci);\t/* MRS: PAT on every CPU (see kernel/build.sh) */\n"),
])
# The boot watchdog (kernel/mrs_bootwdog.c): armed once the boot CPU's local APIC is on.
patch(d + "/arch/x86/x86/cpu.c", "mrs_bootwdog_arm", [
    ("\t\t\tlapic_enable();\n\t\t\tlapic_set_lvt();\n",
     "\t\t\tlapic_enable();\n\t\t\tlapic_set_lvt();\n"
     "#ifdef __x86_64__\n\t\t\t{ extern void mrs_bootwdog_arm(void); mrs_bootwdog_arm(); }\n#endif\n"),
])
# wscons drops the kernel's messages while a program has the screen in graphics mode, a panic's
# included: a crash under mrsd said nothing at all. mrs_dying: mrs_print_stuck(), before a panic.
patch(d + "/dev/wscons/wsdisplay.c", "mrs_dying", [
    ("void\nwsdisplay_cnputc(dev_t dev, int i)\n{\n",
     "int mrs_dying;\t/* MRS: see kernel/build.sh */\n\nvoid\nwsdisplay_cnputc(dev_t dev, int i)\n{\n"),
    ("\tif (!wsdisplay_console_initted)\n\t\treturn;\n\n\tif ((wsdisplay_console_device != NULL) &&\n"
     "\t    (wsdisplay_console_device->sc_scr[0] != NULL) &&\n"
     "\t    (wsdisplay_console_device->sc_scr[0]->scr_flags & SCR_GRAPHICS))\n\t\treturn;\n\n"
     "\tdc = &wsdisplay_console_conf;\n\t(*dc->wsemul->output)(dc->wsemulcookie, &c, 1, 1);\n",
     "\tif (!wsdisplay_console_initted)\n\t\treturn;\n\n\tif (!mrs_dying && panicstr == NULL &&\n"
     "\t    (wsdisplay_console_device != NULL) &&\n"
     "\t    (wsdisplay_console_device->sc_scr[0] != NULL) &&\n"
     "\t    (wsdisplay_console_device->sc_scr[0]->scr_flags & SCR_GRAPHICS))\n\t\treturn;\n\n"
     "\tdc = &wsdisplay_console_conf;\n\t(*dc->wsemul->output)(dc->wsemulcookie, &c, 1, 1);\n"),
])
# A crash while mrsd shows its own buffers (page flips) stayed behind the frozen picture: DRM's
# way back to the console's buffer for a debugger does nothing for atomic drivers (i915). Point
# the planes at it by hand, only when the kernel is going down. Both are linear and 32-bit.
patch(d + "/external/bsd/drm2/i915drm/intelfb.c", "MRS: a crash is seen", [
    ("static bool\nintelfb_shutdown(device_t self, int flags)\n{\n",
     """/* MRS: a crash is seen (see kernel/build.sh); replaces drmfb.c's weak one */
void	mrs_show_console(struct drm_fb_helper *);
void
mrs_show_console(struct drm_fb_helper *helper)
{
	struct intel_fbdev *const fbdev = container_of(helper,
	    struct intel_fbdev, helper);
	struct drm_i915_private *const dev_priv =
	    container_of(helper->dev, struct drm_i915_private, drm);
	struct intel_crtc *crtc;

	if (helper->funcs == NULL || fbdev->vma == NULL ||
	    INTEL_GEN(dev_priv) < 4 || INTEL_GEN(dev_priv) >= 9)
		return;
	for_each_intel_crtc(&dev_priv->drm, crtc) {
		const enum i9xx_plane_id p =
		    to_intel_plane(crtc->base.primary)->i9xx_plane;

		if (!crtc->active ||
		    (I915_READ_FW(DSPCNTR(p)) & DISPLAY_PLANE_ENABLE) == 0)
			continue;
		I915_WRITE_FW(DSPSTRIDE(p), helper->fb->pitches[0]);
		I915_WRITE_FW(DSPSURF(p), (uint32_t)fbdev->vma->node.start);
		(void)I915_READ_FW(DSPSURF(p));
	}
}

static bool
intelfb_shutdown(device_t self, int flags)
{
"""),
])
patch(d + "/external/bsd/drm2/drm/drmfb.c", "mrs_dying", [
    ("static int\ndrmfb_genfb_enable_polling(void *cookie)\n{\n",
     """void	mrs_show_console(struct drm_fb_helper *);
void	mrs_show_console_none(struct drm_fb_helper *);
void
mrs_show_console_none(struct drm_fb_helper *helper)
{
}
__weak_alias(mrs_show_console, mrs_show_console_none);

static int
drmfb_genfb_enable_polling(void *cookie)
{
"""),
    ("\treturn drm_fb_helper_debug_enter_fb(sc->sc_da.da_fb_helper);\n",
     "\textern int mrs_dying;\n\n\tif (mrs_dying || panicstr != NULL || db_active)\n\t\tmrs_show_console(sc->sc_da.da_fb_helper);\n"
     "\treturn drm_fb_helper_debug_enter_fb(sc->sc_da.da_fb_helper);\n"),
    ("#include <sys/kauth.h>\n", "#include <sys/kauth.h>\n#include <sys/systm.h>\n#include <ddb/db_active.h>\n"),
])
patch(d + "/dev/sysmon/swwdog.c", "mrs_print_stuck", [
    ("\tif (do_panic)\n\t\tpanic(",
     "\tif (do_panic) {\n#ifdef __x86_64__\n\t\textern void mrs_print_stuck(void);\n\n"
     "\t\tmrs_print_stuck();\n#endif\n\t\tpanic("),
    ("timer expired\");\n\telse\n", "timer expired\");\n\t} else\n"),
])
patch(d + "/arch/amd64/amd64/trap.c", "mrs_bootwdog_nmi", [
    ("\tconst int type = T_NMI;\n\n\tif (nmi_dispatch(frame))\n",
     "\tconst int type = T_NMI;\n\textern int mrs_bootwdog_nmi(struct trapframe *);\n\n"
     "\tif (mrs_bootwdog_nmi(frame))\n\t\treturn;\n\tif (nmi_dispatch(frame))\n"),
])
patch(d + "/kern/init_main.c", "rootbusy", [
    ("\t\tif ((error = vfs_mountroot())) {\n",
     "\t\terror = vfs_mountroot();\n"
     "\t\tfor (int mrs_try = 0; error == EBUSY && mrs_try < 100; mrs_try++) {\n"
     "\t\t\tkpause(\"rootbusy\", false, MAX(mstohz(50), 1), NULL);\n"
     "\t\t\terror = vfs_mountroot();\n\t\t}\n"
     "\t\tif (error) {\n"),
])
patch(d + "/kern/init_main.c", "devices finalized", [
    ("\tconfig_finalize();\n\n\tsysctl_finalize();\n",
     "\tmrs_kmark(\"kernel: config_finalize (wait for devices)\");\n\tconfig_finalize();\n"
     "\tmrs_kmark(\"kernel: devices finalized\");\n\n\tsysctl_finalize();\n"),
])
PY
export DROP_LINES_FILE=/tmp/mrs-droplines
: >"$DROP_LINES_FILE"
say "generating $CONF for $MACHINE"
for i in $(seq 1 60); do
    KEEP_OPTIONS=${KEEP_OPTIONS:-} KEEP_OPTION_RE=${KEEP_OPTION_RE:-} MACHINE=$MACHINE python3 "$IN/image/netbsd/storm/kernel/mkconf.py" "$CONFDIR/GENERIC" "$SRC/sys" > "$CONFDIR/$CONF"
    # ROOT_ON=sd0a: a kernel whose root is fixed instead of found from the boot device. The iMac
    # G4 loads this one from its internal disk, while the root is on the USB stick (its firmware
    # will not boot from the stick).
    # mrsd draws 32-bit pixels only; radeonfb (iBook G4's Radeon Mobility 9200) starts at 8 bpp.
    [ "$MACHINE" = macppc ] && printf 'options \tRADEONFB_DEPTH_32\n' >>"$CONFDIR/$CONF"
    # At 100 Hz a sleep of 1 ms takes 10 to 20, longer than half a refresh: gffb has no interrupt for
    # that, so mrsd polls for the moment it can show the next picture.
    [ "$MACHINE" = macppc ] && printf 'options \tHZ=1000\n' >>"$CONFDIR/$CONF"
    # BWN_DEBUG=1: bwn's diagnostic sysctls (driver/bwn/docs/debugging.md)
    [ "${BWN_DEBUG:-0}" = 1 ] && printf 'options \tBWN_DEBUG\n' >>"$CONFDIR/$CONF"
    # amd64: no acpibat - its periodic status refresh panics on the MacBook Air
    # (2026-10-20 21:57 photo: use-after-free 0xcacacaca in AcpiPsCompleteOp via
    # acpibat_update_status; intermittent, kills every boot within minutes and
    # masqueraded as the "mid-scan freeze" all week).  Bench appliance: no
    # battery monitoring needed.
    [ "$MACHINE" = amd64 ] && printf 'no\tacpibat* at acpi?\n' >>"$CONFDIR/$CONF"
    # ... and the battery comes back the SBS way instead (see install_sbs_tree):
    # compiled into every kernel whose arch pulls in the ACPI file set (amd64,
    # i386 - all Intel Macs).  It attaches only to an ACPI0002 node, so machines
    # without an SBS battery behind the EC never see it; on arches without
    # files.acpi (macppc) the line would fail config(1) with an unknown device,
    # so it is skipped there.
    if grep -q 'dev/acpi/files.acpi' "$SRC/sys/arch/$MACHINE/conf/files.$MACHINE"; then
        printf 'sbsbat*\tat acpi?\n' >>"$CONFDIR/$CONF"
        # The SMC's power keys (smc_power.c, same tree) stay out for now: on the
        # MacBookAir7,2 apple_smc's handshake times out on every command (ETIMEDOUT,
        # even the key count), and applesmc has no pmf handler, so it alone made
        # every S3 abort ("Devices without power management support").
        #printf 'applesmc*\tat acpi?\nsmcpwr*\tat applesmcbus?\n' >>"$CONFDIR/$CONF"
    fi
    [ -n "${ROOT_ON:-}" ] && sed -i "s/^config[[:space:]]*netbsd[[:space:]]*root on ? type ?/config\t\tnetbsd\troot on ${ROOT_ON} type ffs/" "$CONFDIR/$CONF"
    rm -rf /tmp/cfgcheck
    ERR=$( ( cd "$SRC" && "$TOOLS/bin/nbconfig" -s "$SRC/sys" -b /tmp/cfgcheck "$CONFDIR/$CONF" ) 2>&1 || true )
    [ -f /tmp/cfgcheck/Makefile ] && break
    # "MRS:634: `iic* at gpioiic?' is orphaned" -> drop exactly that line and try again
    N=$(echo "$ERR" | sed -n "s/^[^:]*:\([0-9]*\): .*is orphaned.*/\1/p" | head -1)
    if [ -z "$N" ]; then echo "$ERR" | tail -15; echo "config failed (not an orphan)"; exit 1; fi
    LINE=$(sed -n "${N}p" "$CONFDIR/$CONF" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//')
    say "  orphan line $N dropped: $LINE"
    echo "$LINE" >>"$DROP_LINES_FILE"
done
[ -f /tmp/cfgcheck/Makefile ] || { echo "config failed"; exit 1; }
say "$CONF: $(grep -vc '^#\|^$' "$CONFDIR/$CONF") lines (GENERIC: $(grep -vc '^#\|^$' "$CONFDIR/GENERIC"))"
[ "${CONFIG_ONLY:-0}" = 1 ] && { echo "config OK"; exit 0; }

rm -rf "$OBJ/sys/arch/$MACHINE/compile/$CONF"
say "building the $CONF kernel"
( cd "$SRC" && ./build.sh -j "$JOBS" -u -m "$MACHINE" -T "$TOOLS" -O "$OBJ" -V "ALL_KERNELS=$CONF" kernels ) 2>&1 | tail -${TAIL:-15}
K=$(find "$OBJ" -type f -name netbsd -path "*/$CONF/*" -print -quit)
[ -n "$K" ] || { echo "no kernel produced"; exit 1; }
mkdir -p "$OUT"
cp "$K" "$OUT/netbsd-$CONF"
STRIP=$(ls "$TOOLS"/bin/*-strip | head -1)
# QEMU's OpenBIOS keeps its free-memory list at 0x858000 and dies in the first firmware call that
# allocates if the kernel has initialized data there (zeroed bss is fine). Apple's firmware is
# other code, but such a kernel cannot be tested: make it smaller (mkconf.py).
if [ "$MACHINE" = macppc ]; then
    python3 - "$K" <<'PY'
import struct, sys
b = open(sys.argv[1], "rb").read()
ph, n = struct.unpack(">I", b[28:32])[0], struct.unpack(">H", b[44:46])[0]
for i in range(n):
    t, _, va, _, size = struct.unpack(">5I", b[ph + i * 32:ph + i * 32 + 20])
    if t == 1:
        print(f"kernel data ends at {va + size:#x} (QEMU limit 0x858000)")
        if va <= 0x858000 + 32 and va + size > 0x858000:
            sys.exit("this kernel would crash QEMU's OpenBIOS, see build.sh")
PY
fi
cp "$K" "$OUT/netbsd-$CONF.stripped"
# -d, not -s: drop debug sections only and keep the symbol table, so DDB names the functions
# in a panic backtrace on the appliance's screen. With -s every frame read "?() at 0x...", and
# the photo could only be decoded against the exact unstripped build, which a later build had
# already overwritten (MacBookAir7,2 panic, 2026-10-20). The file keeps its .stripped name.
"$STRIP" -d "$OUT/netbsd-$CONF.stripped" || true
gzip -9 -c "$OUT/netbsd-$CONF.stripped" > "$OUT/netbsd-$CONF.stripped.gz"
ls -la "$OUT"
for d in bwn_pci_attach uwsp_attach fthd_attach i915drmkms_attach genfb_attach; do
    printf '%-22s %s\n' "$d" "$(strings "$OUT/netbsd-$CONF.stripped" | grep -c "$d" || true)"
done

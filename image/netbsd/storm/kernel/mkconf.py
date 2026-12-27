#!/usr/bin/env python3
"""Generate the appliance kernel config from GENERIC.

  mkconf.py GENERIC [SYSDIR] > MRS

GENERIC attaches every driver NetBSD has; an appliance that boots from a USB
stick, draws to a framebuffer and talks over Ethernet or WiFi needs a small
fraction of them, and every unused one costs kernel size (read from the stick at
boot) and probe time. Rather than maintain a second 600-line config by hand, this
keeps GENERIC as the source of truth and removes families by name, so a NetBSD
update carries over. What is removed, and why, is in the tables below.

Kept on purpose: all display drivers (i915/radeon/nouveau DRM, vga, genfb), ACPI,
USB (HID, mass storage, Ethernet and WiFi dongles), the Broadcom/Atheros/Marvell
NICs and WiFi chips Macs actually shipped with, bpf (dhcpcd needs it), pty.
"""
import os, re, sys

# Device names dropped wherever they appear (first word of an `x* at y?` line,
# digits and stars stripped).
DROP_DEVICES = set("""
fdc fd hyperv vmt viac7temp powernow hypervisor xenbus xencons xennet xbd vmbus hvkbd hvn hvs hvheartbeat hvshutdown hvtimesync
ipmi ipmi_acpi aibs asus fujbp fujhk joy lpt mpu qemufwcfg sdhc sony spic thinkpad tpm ug valz wb wmidell wmieeepc wmihp wmimsi
acpidalb acpifan acpihed acpivmgenid acpiwdrt acpiwmi apei
puc amdpcib pwdog fwhrng aapic hifn ubsec cy cz amdnb_misc amdtemp amdsmn amdzentemp amdpm nfsmbc nfsmb piixpm ichsmb ismt dwiic
igpio ihidev ims iop iopsp gpio gpioow onewire owtemp nct
adv adw ahc ahd bha dpt iha isp mfi mfii mly mpt mpii njs pcscp siop esiop trm aic esp spc
aac amr arcmsr cac ciss icp mlx twe twa icpsp st ch ses ss uk
pciide acardide aceride ahcisata artsata cmdide cypide hptide iteide ixpide jmide mvsata optiide piixide pdcide pdcsata satalink
siisata siside slide svwsata toshide viaide wdc atabus wd atapibus nvme
age alc ale an aq atw bce bnx cas dge ena ep epic et ex fxp gem gsip hme iavf igc ipw iwi iwm iwn ixg ixl ixv jme kse lii malo mcx
mtd ne ntwoc pcn ral re rge rtk rtw rtwn sf sip sk skc ste stge ti tl tlp txp vge vmx vr xge wpi awi cnw cs mbe ray sm xi xirc mhzc
auacer auich auixp autri auvia clcs clct cmpci eap emuxki esa esm eso fms neo sv yds opl spkr midi
coram cxdtv bktr dtv radio btuart bcsp bt3c btbc sbt ubt aubtfwl bthub bthidev btms btkbd btmagic btsco
rtsx sdmmc weasel virtio pvscsi fwohci ieee1394if fwip sbp
udl ulpt umodem ucom uhso uaudio umidi uirda irframe stuirda ustir udsir irmce cir uark ubsa uchcom uftdi uipaq umct uplcom uslsa
uvscom umcs uxrcom uberry uipad uvisor ukyopon usscanner utoppy udsbr slurm u3g ugensa pseye auvitek emdtv ualea uts uep
uthum ucycom umcpmio umodeswitch ugenif
cbb cardslot cardbus pcmcia pcmcom slhci
wss ym sb gus pas ess guspnp oboe gcscaudio vald pcic tcic isapnp eisa mca pceb ed edc elmc we ate tra le fmv ec eg el ef ai ix iy lc
nele bicc aha ahb uha sea wds lms mms glxsb geodegcb geodewdog geodecntr nsclpcsio alipm gcscide geodeide rccide rdcide schide stpcide
bcsp btuart vte
""".split())

# `x at BUS?` lines dropped when the parent bus is one of these.
DROP_BUSES = {"pcmcia", "cardbus", "cardslot", "xirc", "mhzc", "pcmcom", "hypervisor", "xenbus", "vmbus", "iop", "ataraid",
              "fwohci", "ieee1394if", "sdmmc", "gpiobus", "atapi", "ata", "virtio", "bthub", "iic", "onewire"}

# Per-architecture additions found by kernel/build.sh when nbconfig reports an
# orphan (a device whose parent this config dropped).
DROP_DEVICES |= set(filter(None, os.environ.get("DROP_EXTRA", "").split(",")))

# Whole lines (exact text) to drop, one per line in $DROP_LINES_FILE; written by
# kernel/build.sh when nbconfig reports an orphaned line.
DROP_LINES = set()
_f = os.environ.get("DROP_LINES_FILE")
if _f and os.path.exists(_f):
    DROP_LINES = {l.rstrip("\n") for l in open(_f) if l.strip()}

# PCI NICs that are dead weight on an x86 Mac but can be the *only* onboard Ethernet
# on a PowerPC one (Apple's GMAC is `gem`; some G4 boards carry tulip/fxp/re/sk
# parts). Kept on macppc.
PPC_KEEP_NICS = set("""age alc ale aq cas dge ena ep epic et ex fxp gem gsip hme igc jme kse lii mtd ne nfe pcn re rge rtk sf sip sk skc
ste stge ti tl tlp txp vge vmx vr xge""".split())
# Likewise the ATA/IDE stack and the NCR SCSI: PowerPC Macs boot from and expect
# their internal (and QEMU's) disks there, and USB boot is not available on every
# model. (x86 retains the AHCI subset below.)
PPC_KEEP_STORAGE = set("""pciide acardide aceride ahcisata artsata cmdide cypide hptide iteide ixpide jmide mvsata optiide piixide
pdcide pdcsata satalink siisata siside slide svwsata toshide viaide wdc atabus wd atapibus esp""".split())
# macppc keeps every GENERIC *option* too. Dropping them (DDB, KTRACE, SYSV IPC, ...)
# produced kernels that took a data-access trap *inside an Open Firmware call* just
# after the interrupt controller attached, under QEMU's OpenBIOS. Cause (2026-12-24): OpenBIOS
# keeps its list of free memory at 0x858000, inside where the kernel is loaded. It survives
# zeros there (bss, or nothing) and crashes on anything else. build.sh checks that address.
# Options cost almost nothing here; the trim comes from the device list.
if os.environ.get("MACHINE") == "macppc":
    if not os.environ.get("KEEP_OPTIONS"):
        os.environ["KEEP_OPTIONS"] = "1"
    DROP_DEVICES -= PPC_KEEP_NICS | PPC_KEEP_STORAGE
    DROP_DEVICES.add("atu")     # Atmel USB WiFi sticks: 150 KB of built-in firmware, see above
    DROP_BUSES -= {"ata", "atapi", "ataraid"}
else:
    # x86: AHCI for internal roots and for ATA standby when booted from USB.
    DROP_DEVICES -= {"ahcisata", "atabus", "wd"}
    DROP_BUSES -= {"ata"}

# iic (I2C) is how the PowerMac's video PLL and sensors are reached; only the x86
# I2C parents are dropped.
if os.environ.get("MACHINE") == "macppc":
    DROP_BUSES.discard("iic")

DROP_PSEUDO = set("""bthfive crypto swcrypto bio ccd cgd raid fss md vnd carp ppp pppoe sl irframetty gre gif ipsecif stf vlan bridge
vether agr l2tp lagg npf accf_data accf_http sequencer lockstat pad ataraid vcoda putter""".split())

# DDB stays (GENERIC: DDB, DDB_COMMANDONENTER="trace;show registers"): a panic stops in the
# debugger with the backtrace on the screen instead of rebooting the appliance, which on a Mac
# without serial is the only way to read it.
DROP_OPTIONS = re.compile(r"""^options\s+(
    INCLUDE_CONFIG_FILE|KTRACE|SYSVMSG|SYSVSEM|SYSVSHM|USERCONF|SYSCTL_INCLUDE_DESCR|USER_LDT|XENPVHVM|XEN|
    KDTRACE_HOOKS|COMPAT_NETBSD32|EXEC_ELF32|QUOTA2?|UFS_ACL|UFS_EXTATTR|LFS_DIRHASH|NFSSERVER|
    IPSEC|NETATALK|PPP_\w+|PCIVERBOSE|SCSIVERBOSE|HDAUDIOVERBOSE|NFS_BOOT_\S+|ATADEBUG|RAID_AUTOCONFIG|MEMORY_DISK_\w+|
    VND_COMPRESSION|SVS|PCPU_IDT|SPECTRE_V2_GCC_MITIGATION|NTP
)\b""", re.X)

FILESYSTEMS = "FFS MSDOSFS TMPFS PTYFS PROCFS KERNFS".split()


def dev_name(line):
    m = re.match(r"^([a-z_0-9]+?)[0-9]*\*?\s+at\s+(\S+?)\??\s", line + " ")
    return (m.group(1), m.group(2)) if m else (None, None)


def process(path, sysdir, out):
    for raw in open(path):
        line = raw.rstrip("\n")
        s = line.strip()
        if not s or s.startswith("#"):
            out.append(line)
            continue
        if re.match(r'^include\s+"conf/compat_netbsd\d+\.config"', s):
            # x86 keeps the COMPAT_* options: NetBSD 11 moved kevent(2) and the routing-socket
            # sysctls to new numbers/layouts, and Go binaries (tailscaled) still use the old ones.
            if os.environ.get("KEEP_OPTIONS") or os.environ.get("MACHINE", "amd64") in ("amd64", "i386"):
                out.append(line)
            continue
        if re.match(r'^include\s+"conf/filesystems.config"', s):
            out.append("# filesystems: only what the appliance uses")
            out += [f"file-system\t{f}" for f in FILESYSTEMS]
            continue
        if re.match(r'^include\s+"dev/(virtio/virtio|veriexec)\.config"', s):
            continue
        # Any other *.config include (USB, Bluetooth, ...) is inlined so its device
        # list goes through the same filter.
        m = re.match(r'^include\s+"([^"]+\.config)"', s)
        if m and os.path.exists(f"{sysdir}/{m.group(1)}"):
            out.append("# --- inlined: " + m.group(1))
            process(f"{sysdir}/{m.group(1)}", sysdir, out)
            continue
        if re.match(r"^makeoptions\s+(DEBUG=|SPECTRE)", s):
            continue
        if s.startswith("makeoptions") and "COPTS" in s:
            out.append('makeoptions\tCOPTS="-O2"')
            continue
        if DROP_OPTIONS.match(s) and not os.environ.get("KEEP_OPTIONS"):
            keep = os.environ.get("KEEP_OPTION_RE")
            if not (keep and re.match(r"^options\s+(" + keep + r")\b", s)):
                continue
        m = re.match(r"^pseudo-device\s+(\S+)", s)
        if m:
            if m.group(1) not in DROP_PSEUDO:
                out.append(line)
            continue
        if s in DROP_LINES:
            continue
        name, bus = dev_name(s)
        if name and (name in DROP_DEVICES or bus in DROP_BUSES or bus in DROP_DEVICES):
            continue
        out.append(line)


def main(path, sysdir):
    out = []
    process(path, sysdir, out)
    text = "\n".join(out) + "\n"
    # Apple USB trackpads (Fountain/Geyser 1-4: PowerBooks, iBooks, MacBooks up to
    # ~2008). Only macppc's GENERIC has it; x86 GENERIC does not, which would leave
    # those trackpads as plain pointers with no scrolling or tapping. Newer
    # (Wellspring/bcm5974-protocol) trackpads have no NetBSD driver and fall back to
    # the generic HID mouse (motion and click only); see TODO.md.
    if os.environ.get("MACHINE", "amd64") in ("amd64", "i386") and "uatp" not in text:
        text += "\nuatp*\tat uhidev? reportid ?\t# Apple USB trackpads\n"
    # Wellspring trackpads (MacBooks 2008-2015): out-of-tree uwsp, raw finger data -> scroll, taps
    # and three/four-finger gestures (see driver/netbsd-uwsp). It takes the trackpad interface
    # ahead of uhidev/ums, so it is only in the x86 kernels.
    if os.environ.get("MACHINE", "amd64") in ("amd64", "i386"):
        text += "\n# out-of-tree Apple Wellspring trackpad (see driver/netbsd-uwsp)\nuwsp*\tat uhub? port ? configuration ? interface ?\n"
    # The out-of-tree Broadcom driver is PCI and bus-generic but has only ever run on x86.
    # MRS_NO_BWN=1 leaves it out: a chip whose attach hangs the boot (the MacBookAir7,2's
    # BCM4360) can then still be reached over ssh and probed with pcictl.
    if os.environ.get("MACHINE", "amd64") in ("amd64", "i386") and os.environ.get("MRS_NO_BWN") != "1":
        text += "\n# out-of-tree Broadcom BCM43xx-N (see driver/bwn)\nbwn_pci*\tat pci? dev ? function ?\n"
    # The PCIe FaceTime HD camera (see driver/netbsd-fthd). Every Mac that has one is 64-bit.
    if os.environ.get("MACHINE", "amd64") == "amd64":
        text += "\n# out-of-tree FaceTime HD camera (see driver/netbsd-fthd)\nfthd*\tat pci? dev ? function ?\n"
    if os.environ.get("MACHINE", "amd64") in ("amd64", "i386"):
        # Started over the network, the root is a file system the loader put in memory (efiboot/efinetload.c).
        for line in ("options\tMEMORY_DISK_HOOKS", "options\tMEMORY_DISK_DYNAMIC", "pseudo-device\tmd"):
            if not re.search("^" + line.replace("\t", r"\s+") + r"\b", text, re.M):
                text += line + "\n"
        # Keep GENERIC's HEARTBEAT + 15-second default: it diagnoses stuck
        # softints and another CPU's stalled hardclock from the kernel.
        # Hold the panic/backtrace on the framebuffer for bench diagnosis.
        if not re.search(r"^options\s+DDB_ONPANIC(?:=|\s|$)", text, re.M):
            text += "\noptions\tDDB_ONPANIC=1\t# preserve watchdog panic on screen\n"
    sys.stdout.write("# GENERATED by image/netbsd/storm/kernel/mkconf.py from GENERIC - do not edit.\n" + text)


main(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "/work/src/sys")

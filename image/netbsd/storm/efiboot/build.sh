#!/bin/bash
# Build NetBSD's efiboot (x64 and ia32) patched to work on Apple firmware.
# Runs in `netbsd-kernel-build` on the build machine with the mrs-netbsd-storm volume at /work.
#
# Why: the stock loader wedges on Apple EFI while reading /EFI/NetBSD/boot.cfg (the screen
# fills with the EFI memory map and stops; NetBSD 10 and 11, QEMU's EDK2 is unaffected). So
# boot.cfg is not parsed at all: the loader boots /netbsd straight away with fixed flags.
#
#   silent   boot -z, no wait          the normal image
#   verbose  boot -v, 3 s wait         MRS_DEBUG_BOOT=1 (kernel messages stay on the screen)
#
# Output: /work/efi-mrs/{silent,verbose}/{bootx64,bootia32}.efi
set -euo pipefail
SRC=/work/src
EFI=$SRC/sys/arch/i386/stand/efiboot
NBMAKE=/work/tools/bin/nbmake-amd64
say() { echo "==> $*"; }

for flavor in silent verbose; do
    if [ "$flavor" = silent ]; then FLAGS=AB_SILENT; TMO=0; else FLAGS=AB_VERBOSE; TMO=3; fi
    git -C "$SRC" checkout -- sys/arch/i386/stand/efiboot/boot.c sys/arch/i386/stand/efiboot/devopen.c \
        sys/arch/i386/stand/efiboot/Makefile.efiboot sys/arch/i386/stand/efiboot/eficons.c \
        sys/arch/i386/stand/lib/exec.c sys/arch/i386/stand/efiboot/efiboot.c sys/arch/i386/stand/efiboot/efinet.c
    # efifs: a kernel that sits on a volume the firmware can read (HFS+ on Apple) is loaded
    # through the firmware's file system instead of a libsa driver. Falls through otherwise.
    cp "$(dirname "$0")/efifs.c" "$(dirname "$0")/efifs.h" "$(dirname "$0")/efinetload.c" "$EFI/"
    # efiuga: no GOP (2006-07 Macs) -> find the framebuffer through UGA Draw, so the kernel
    # still gets one.
    cp "$(dirname "$0")/efiuga.c" "$(dirname "$0")/efiuga.h" "$EFI/"
    # xz-embedded for netbsd.xz (efifs unpacks it); its xz.h wants the hosted <stddef.h>/<stdint.h>
    cp "$(dirname "$0")"/xz/xz_*.c "$(dirname "$0")"/xz/xz_*.h "$EFI/"
    sed -e 's|include <stddef.h>|include <sys/types.h>|' -e 's|include <stdint.h>|include <sys/stdint.h>|' \
        "$(dirname "$0")/xz/xz.h" >"$EFI/xz.h"
    grep -q 'sys/stdint.h' "$EFI/xz.h"
    python3 - "$EFI" <<'PY'
import sys
d = sys.argv[1]
t = open(d + "/devopen.c").read()
t = t.replace('#include "devopen.h"\n', '#include "devopen.h"\n#include "efifs.h"\n', 1)
a = "\terror = parsebootfile(fname, &fsname, &devname, &unit, &partition,\n\t    (const char **) file);\n\tif (error)\n\t\treturn error;\n"
assert a in t
t = t.replace(a, a + "\tif (*file != NULL && **file != '\\0' && efifs_exists(*file)) {\n"
  "\t\tmemcpy(&file_system[0], &efifs_ops, sizeof(struct fs_ops));\n"
  "\t\tnfsys = 1;\n\t\tf->f_flags |= F_NODEV;\n"
  "\t\treturn 0;\n\t}\n", 1)
open(d + "/devopen.c", "w").write(t)
m = open(d + "/Makefile.efiboot").read()
m = m.replace("SOURCES+= efinet.c efipxe.c", "SOURCES+= efinet.c efipxe.c efifs.c efinetload.c efiuga.c "
  "xz_crc32.c xz_dec_lzma2.c xz_dec_stream.c xz_dec_bcj.c", 1)
assert "efiuga.c" in m
c = open(d + "/eficons.c").read()
c = c.replace('#include "vbe.h"\n', '#include "vbe.h"\n#include "efiuga.h"\n', 1)
g = "\tif (efi_gop == NULL)\n\t\tgoto nofb;\n"
assert g in c
c = c.replace(g, "\tif (efi_gop == NULL) {\n\t\tif (efi_uga_framebuffer(&fb) == 0) {\n"
  "\t\t\tframebuffer_configure(&fb);\n\t\t\treturn;\n\t\t}\n\t\tgoto nofb;\n\t}\n", 1)
open(d + "/eficons.c", "w").write(c)
# Verbose boot (AB_VERBOSE): checkpoints in exec_netbsd, as text while the console exists and
# as colour blocks on the framebuffer after ExitBootServices (blue: framebuffer set, yellow:
# boot services gone, green: jumping to the kernel). For a Mac that resets with a blank screen.
x = open(d + "/../lib/exec.c").read()
def xrep(a, b):
    global x
    assert x.count(a) == 1, a
    x = x.replace(a, b, 1)
xrep("static int howto;\n", "static int howto;\n#ifdef EFIBOOT\n"
  "void efi_fb_mark(int, uint32_t);\nvoid efi_spin(u_int);\n"
  "#define MRSCP(s) do { if (howto & AB_VERBOSE) { printf(\"MRS: %s\\n\", (s)); delay(1500000); } } while (0)\n"
  "#define MRSMARK(n, c) do { if (howto & AB_VERBOSE) { efi_fb_mark((n), (c)); efi_spin(1500); } } while (0)\n"
  "#else\n#define MRSCP(s)\n#define MRSMARK(n, c)\n#endif\n")
xrep("\t\tgoto out;\n\t}\n#ifdef EFIBOOT\n\tBI_ADD(&bi_disk",
     "\t\tgoto out;\n\t}\n\tMRSCP(\"kernel loaded\");\n#ifdef EFIBOOT\n\tBI_ADD(&bi_disk")
xrep("\tuserconf_init();\n", "\tMRSCP(\"modules done\");\n\tuserconf_init();\n")
xrep("\tvbe_commit();\n", "\tMRSCP(\"framebuffer next\");\n\tvbe_commit();\n\tMRSMARK(0, 0x0000ff);\n")
xrep("\tif (callback != NULL)\n\t\t(*callback)();\n",
     "\tMRSCP(\"ExitBootServices next (then blocks on the top edge: yellow, green)\");\n"
     "\tif (callback != NULL)\n\t\t(*callback)();\n\tMRSMARK(1, 0xffff00);\n")
xrep("\tstartprog(entry, BOOT_NARGS, boot_argv,", "\tMRSMARK(2, 0x00ff00);\n\tstartprog(entry, BOOT_NARGS, boot_argv,")
# Boot timing: TSC reads (the TSC counts from the CPU reset) at the loader's entry, after the
# kernel is read, after the framebuffer is set and before ExitBootServices (a read at the jump
# itself comes after the kernel's copy of bootinfo and never arrives), for the kernel's hw.mrs.boottrace
# (bootinfo type 0x4d52, struct btinfo_mrsboot in kernel/mrs_boottrace.c).
xrep("static int howto;\n#ifdef EFIBOOT\n", "static int howto;\n#ifdef EFIBOOT\n"
  "extern uint64_t mrs_tsc0;\n"
  "static struct { struct btinfo_common common; uint64_t tsc[8]; } bi_mrsboot;\n"
  "static uint64_t\nmrs_rdtsc(void)\n{\n\tuint32_t lo, hi;\n\n"
  "\t__asm volatile(\"rdtsc\" : \"=a\"(lo), \"=d\"(hi));\n\treturn (uint64_t)hi << 32 | lo;\n}\n")
xrep("\tMRSCP(\"kernel loaded\");\n", "\tMRSCP(\"kernel loaded\");\n#ifdef EFIBOOT\n"
  "\tbi_mrsboot.tsc[0] = mrs_tsc0;\n\tbi_mrsboot.tsc[1] = mrs_rdtsc();\n"
  "\tBI_ADD(&bi_mrsboot, 0x4d52, sizeof(bi_mrsboot));\n#endif\n")
xrep("\tif (callback != NULL)\n\t\t(*callback)();\n\tMRSMARK(1",
     "#ifdef EFIBOOT\n\tbi_mrsboot.tsc[2] = mrs_rdtsc();\n#endif\n\tif (callback != NULL)\n\t\t(*callback)();\n\tMRSMARK(1")
xrep("\tMRSCP(\"modules done\");\n", "\tMRSCP(\"modules done\");\n#ifdef EFIBOOT\n\tbi_mrsboot.tsc[4] = mrs_rdtsc();\n#endif\n")
xrep("\tMRSCP(\"framebuffer next\");\n", "\tMRSCP(\"framebuffer next\");\n#ifdef EFIBOOT\n\tbi_mrsboot.tsc[5] = mrs_rdtsc();\n#endif\n")
xrep("\tMRSMARK(0, 0x0000ff);\n", "\tMRSMARK(0, 0x0000ff);\n#ifdef EFIBOOT\n\tbi_mrsboot.tsc[3] = mrs_rdtsc();\n#endif\n")
e = open(d + "/efiboot.c").read()
a = "EFI_STATUS EFIAPI efi_main(EFI_HANDLE, EFI_SYSTEM_TABLE *);\n"
assert e.count(a) == 1
e = e.replace(a, a + "uint64_t mrs_tsc0;\t/* TSC at the loader's entry, for the boot trace */\n", 1)
a = "\textern char twiddle_toggle;\n\n\tIH = imageHandle;\n"
assert e.count(a) == 1
e = e.replace(a, "\textern char twiddle_toggle;\n\tuint32_t mrs_lo, mrs_hi;\n\n"
  "\t__asm volatile(\"rdtsc\" : \"=a\"(mrs_lo), \"=d\"(mrs_hi));\n"
  "\tmrs_tsc0 = (uint64_t)mrs_hi << 32 | mrs_lo;\n\tIH = imageHandle;\n", 1)
open(d + "/efiboot.c", "w").write(e)
open(d + "/../lib/exec.c", "w").write(x)
open(d + "/Makefile.efiboot", "w").write(m)
PY
    # Keep the GOP mode the firmware is in (the stock default 1024x768 on a 1280x800 MacBook7,1
    # panel garbles the screen), and check the GOP base and stride against memory before the
    # kernel gets them (efi_gop_verify in efiuga.c; it prints its findings in the verbose loader).
    python3 - "$EFI/eficons.c" "$([ "$flavor" = verbose ] && echo 1 || echo 0)" <<'PY'
import sys
p, verbose = sys.argv[1], sys.argv[2]; c = open(p).read()
def rep(a, b):
    global c
    assert c.count(a) == 1, a
    c = c.replace(a, b, 1)
rep("\t\tbestmode = efi_find_gop_mode(DEFAULT_GOP_MODE);\n",
    "\t\tbestmode = efi_gop->Mode->Mode;\t/* MRS: keep the firmware's mode */\n")
rep("\tstatus = uefi_call_wrapper(efi_gop->SetMode, 2, efi_gop,\n\t    bestmode);\n",
    "\tstatus = bestmode == (INT32)efi_gop->Mode->Mode ? EFI_SUCCESS :\n"
    "\t    uefi_call_wrapper(efi_gop->SetMode, 2, efi_gop, bestmode);\n")
rep("\tframebuffer_configure(&fb);\n\treturn;\n\nnofb:",
    "\tefi_gop_verify(efi_gop, &fb, " + verbose + ");\n\tframebuffer_configure(&fb);\n\treturn;\n\nnofb:")
open(p, "w").write(c)
PY
    python3 - "$EFI/boot.c" "$FLAGS" "$TMO" <<'PY'
import re, sys
path, flags, tmo = sys.argv[1:4]
t = open(path).read()
def once(pat, repl):
    global t
    n = len(re.findall(pat, t, re.M))
    assert n == 1, f"{pat!r} matched {n} times"
    t = re.sub(pat, lambda m: repl, t, count=1, flags=re.M)
once(r'^#include "devopen.h"$',
     '#include "devopen.h"\n#include "efifs.h"\n'
     '/* MRS: boot.cfg parsing wedges on Apple firmware; skip it and use fixed behaviour. */\n'
     f'#define MRS_BOOTFLAGS {flags}\n#define MRS_TIMEOUT {tmo}\n'
     'static int mrs_noparse(const char *fn) { (void)fn; return -1; }\n'
     '#define parsebootconf(x) mrs_noparse(x)\n'
     '/* MRS: long mode (CPUID 0x80000001 EDX bit 29). Only the ia32 loader can meet a CPU without it. */\n'
     'static int\nmrs_cpu_lm(void)\n{\n#ifdef __i386__\n'
     '\tuint32_t a, b, c, d;\n'
     '\t__asm volatile("xchgl %%ebx, %1; cpuid; xchgl %%ebx, %1" : "=a"(a), "=r"(b), "=c"(c), "=d"(d) : "a"(0x80000000));\n'
     '\tif (a < 0x80000001)\n\t\treturn 0;\n'
     '\t__asm volatile("xchgl %%ebx, %1; cpuid; xchgl %%ebx, %1" : "=a"(a), "=r"(b), "=c"(c), "=d"(d) : "a"(0x80000001));\n'
     '\treturn (d >> 29) & 1;\n#else\n\treturn 1;\n#endif\n}')
once(r'^\t/\*\n\t \* If console set in boot.cfg, switch to it\.',
     '\tbootcfg_info.timeout = MRS_TIMEOUT;\n\t/*\n\t * If console set in boot.cfg, switch to it.')
once(r'^\t\tbootit\(names\[currname\]\[0\], 0\);$',
     '\t\t/* Started over the network: a kernel and a root that lives in memory. */\n'
     '\t\tif (efinet_wanted()) {\n'
     '\t\t\tconst char *k = mrs_cpu_lm() ? "netbsd.xz" : "netbsd32.xz";\n'
     '\t\t\tif (efinet_load(k, mrs_cpu_lm() ? "netroot.xz" : "netroot32.xz") == 0) {\n'
     '\t\t\t\tstrlcpy(bi_root.devname, "md0a", sizeof(bi_root.devname));\n'
     '\t\t\t\tfs_add(__UNCONST(mrs_cpu_lm() ? "/netroot.xz" : "/netroot32.xz"));\n'
     '\t\t\t\tbootit(k, MRS_BOOTFLAGS);\n'
     '\t\t\t}\n'
     '\t\t\tprintf("Could not start. Switch the Mac off, and try again.\\n");\n'
     '\t\t\tfor (;;)\n\t\t\t\tdelay(1000000);\n'
     '\t\t}\n'
     '\t\t/* The x86 stick carries an i386 kernel and root next to the amd64 ones, for Core Duo/Solo\n'
     '\t\t * Macs: their CPU has no long mode and resets on the amd64 kernel. */\n'
     '\t\tif (!mrs_cpu_lm() && efifs_exists("netbsd32.gz")) {\n'
     '\t\t\tif (MRS_BOOTFLAGS & AB_VERBOSE)\n'
     '\t\t\t\tprintf("MRS: 32-bit CPU (no long mode): i386 kernel, root mrs-root32\\n");\n'
     '\t\t\tstrlcpy(bi_root.devname, "NAME=mrs-root32", sizeof(bi_root.devname));\n'
     '\t\t\tbootit("netbsd32.gz", MRS_BOOTFLAGS);\n'
     '\t\t}\n'
     '\t\t/* kernel on a firmware-readable volume (the Apple HFS+ stick): root is the wedge "mrs-root" */\n'
     '\t\tif (efifs_exists("netbsd.xz") || efifs_exists("netbsd.gz") || efifs_exists("netbsd"))\n'
     '\t\t\tstrlcpy(bi_root.devname, "NAME=mrs-root", sizeof(bi_root.devname));\n'
     '\t\t/* netbsd.xz first (efifs unpacks it: fewer bytes off the stick); on failure, netbsd.gz */\n'
     '\t\tif (efifs_exists("netbsd.xz"))\n'
     '\t\t\tbootit("netbsd.xz", MRS_BOOTFLAGS);\n'
     '\t\tbootit(names[currname][0], MRS_BOOTFLAGS);')
# The stock loop retries "foo.gz" with AB_VERBOSE hard-coded, and the stick only has netbsd.gz, so
# every "silent" boot was verbose: the MRSCP/MRSMARK pauses above (about 10.5 s) and a kernel that
# printed every probe line to the console. Use our flags there too.
once(r'^\t\tbootit\(names\[currname\]\[1\], AB_VERBOSE\);$',
     '\t\tbootit(names[currname][1], MRS_BOOTFLAGS);')
open(path, "w").write(t)
PY
    # A packet the card cannot send (no link yet) must not stop the loader for good.
    python3 - "$EFI/efinet.c" <<'PY'
import sys
c = open(sys.argv[1]).read()
def rep(a, b):
    global c
    assert c.count(a) == 1, a
    c = c.replace(a, b, 1)
rep("\t/* Wait for the buffer to be transmitted */\n\tdo {\n", "\t/* Wait for the buffer to be transmitted */\n\tsatime_t t = getsecs();\n\tdo {\n")
rep("\t} while (!EFI_ERROR(status) && buf == NULL);\n", "\t} while (!EFI_ERROR(status) && buf == NULL && getsecs() - t < 2);\n")
open(sys.argv[1], "w").write(c)
PY
    for target in bootx64 bootia32; do
        say "$flavor $target"
        ( cd "$EFI/$target" && "$NBMAKE" cleandir >/dev/null 2>&1 || true
          "$NBMAKE" dependall >/tmp/efi-$flavor-$target.log 2>&1 || { tail -30 /tmp/efi-$flavor-$target.log; exit 1; } )
        mkdir -p /work/efi-mrs/$flavor
        cp "/work/obj/sys/arch/i386/stand/efiboot/$target/$target.efi" /work/efi-mrs/$flavor/$target.efi
    done
done
git -C "$SRC" checkout -- sys/arch/i386/stand/efiboot/boot.c sys/arch/i386/stand/efiboot/devopen.c \
    sys/arch/i386/stand/efiboot/Makefile.efiboot sys/arch/i386/stand/efiboot/eficons.c \
        sys/arch/i386/stand/lib/exec.c sys/arch/i386/stand/efiboot/efiboot.c sys/arch/i386/stand/efiboot/efinet.c
rm -f "$EFI/efifs.c" "$EFI/efifs.h" "$EFI/efinetload.c" "$EFI/efiuga.c" "$EFI/efiuga.h" "$EFI"/xz_*.c "$EFI"/xz_*.h "$EFI/xz.h"
ls -la /work/efi-mrs/*/

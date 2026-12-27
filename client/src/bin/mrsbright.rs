// mrsbright - internal panel backlight control for the NetBSD appliance.
//
// This is the *physical* 1366x768 eDP panel of the MacBookAir that acts as the
// remote screen. It is unrelated to server/Sources/mrs-server/Brightness.swift,
// which dims the transmitted image in software.
//
// ---------------------------------------------------------------------------
// How the panel is actually controlled here
// ---------------------------------------------------------------------------
// The machine is a MacBookAir (Haswell, i5-4570R) running NetBSD 11 with the
// Apple ACPI tables. The panel is driven by the Intel Display Core Panel (DCP)
// inside the iGPU, which NetBSD binds as i915drmkms0 at 00:02.0 and exposes as
// intelfb0. Neither the i915 driver nor envsys has any backlight support here
// (`envstat -D` lists only acpiacad0, acpibat0, coretemp0, coretemp1; i915's
// modparams have no backlight knob), so the control surface is ACPI video.
//
// acpivga0 exposes eight ACPI video output devices. Only DD02, bound as
// acpiout1, is connected - it is the internal panel. Its DSDT methods are the
// whole story:
//
//   \_SB.PCI0.DD02._BCL()   -> Package(0x12){ 80, 47, 0, 7, 13, 20, 27, 33, 40,
//                                          47, 53, 60, 67, 73, 80, 87, 93, 100 }
//   \_SB.PCI0.DD02._BCM(v)  -> if (v >= 0 && v <= 0x64) {
//                                  \_SB.PCI0.IGPU.AINT(1, v);
//                                  BRTL = v;
//                              }
//   \_SB.PCI0.DD02._BQC()   -> Return (BRTL)
//
// and AINT(1, v) is:
//
//   BCLP = ((v * 0xFF) / 0x64) | 0x80000000;
//   ASLC = 0x02;
//   ASLE = 0x01;
//
// BCLP/ASLC live in an OperationRegion whose base is the runtime value ASLB, so
// BCLP is ASLB + 0x310; ASLE is separately at PCI config +0xA4. Those are
// exactly the Intel DCP software-brightness registers the Linux i915 driver
// calls GEN6_BLCP (0x310), GEN6_ASLC (0x304) and GEN6_ASLE (0xA4): bit 31 of
// BCLP is the "software control enabled" latch and the low byte is the 0..255
// level. This is the NetBSD equivalent of the untyped IOMFBBrightnessLevel
// property macOS uses, reached through the same DSDT methods macOS calls.
//
// NetBSD's ACPI video driver surfaces _BCM as a writable sysctl and snaps the
// requested value to the nearest _BCL entry, so the usable values are the 16
// distinct ones below, not all 101 integers. Asking for 55 lands on 53.
//
// `hw` reads the register back out of /dev/mem. That is what proves the sysctl
// is not just a cache that agrees with itself: BCLP was observed tracking
// _BCM as 0x80000087 at 53%, 0x80000021 at 13% and 0x800000ff at 100%, which
// is (v * 255) / 100 with bit 31 set, exactly as AINT computes it.
//
// ---------------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------------
//   mrsbright                 report current brightness, range and levels
//   mrsbright get             same as above
//   mrsbright set <0-100>     set brightness (snaps to the nearest _BCL level)
//   mrsbright set --exact <n> set, refusing to snap; fails if <n> is not a
//                             level the panel offers
//   mrsbright levels          list the discrete levels the panel accepts
//   mrsbright hw              read the raw DCP register, to show what the
//                             hardware actually holds (diagnostics only)
//   mrsbright help
//
// Exit status: 0 success, 1 runtime failure, 2 unsupported (wrong platform,
// no ACPI video backlight node, no DCP register).
//
// Root is required to write, and also for `hw`, which reads physical memory.
// `get` and `levels` work unprivileged.

use std::process::ExitCode;

// The sysctl NetBSD's acpi video driver creates for the brightness level of
// each connected ACPI output device. On this machine exactly one exists:
// acpiout1 == DD02 == the internal eDP panel.
//
// Two forms on purpose. sysctlbyname() takes a C string and derives the MIB by
// walking it to the NUL; handing it a bare &str pointer makes it run off the
// end of the literal and report ENOENT for a sysctl that plainly exists.
const SYSCTL_NAME: &std::ffi::CStr = c"hw.acpi.acpiout1.brightness";
const SYSCTL_NAME_STR: &str = "hw.acpi.acpiout1.brightness";

// DD02._BCL returns 18 values with duplicates (80, 47 and 0 appear once as
// index sentinels and again in the ramp). NetBSD's acpi video driver dedupes
// and sorts them before storing, and it snapped 55 to 53 in testing, so this
// is the set of values the panel will actually accept.
const LEVELS: &[u32] = &[0, 7, 13, 20, 27, 33, 40, 47, 53, 60, 67, 73, 80, 87, 93, 100];

// AINT(1, v) rejects anything outside this, and the ACPI video driver clamps
// its sysctl to 0..100 as well.
const PERCENT_MAX: u32 = 100;

// The DCP brightness block, described by Field (IGDM) in the DSDT:
//
//   Offset (0x300), ARDY, 32, ASLC, 32, TCHE, 32, ALSI, 32, BCLP, 32,
//               PFIT, 32, CBLV, 32, BCLM, 320, ...
//
// BCLP is the backlight level, 0..255 in its low byte, with bit 31 as the latch
// that hands panel brightness to software. AINT() sets ASLC=2 and ASLE=1
// alongside it; on this machine ASLC reads back as 0 afterwards, but BCLP is
// the register that actually carries the level.
const DCP_REG_BASE: u64 = 0x300;
const DCP_ARDY: u64 = 0x300;
const DCP_TCHE: u64 = 0x308;
const DCP_BCLP: u64 = 0x310;
const DCP_CBLV: u64 = 0x318;
const BCLP_LATCH: u32 = 0x8000_0000;

// Where the aperture that holds that block is. This is the trap in the whole
// thing: \_SB.PCI0.IGPU declares
//
//   OperationRegion (IGDM, SystemMemory, ASLB, 0x2000)
//
// and ASLB is not a constant and not a MCH BAR. It is a 32-bit field at
// Offset(0xAA) inside the ACPI GNVS block, which the DSDT also declares
// literally as OperationRegion (GNVS, SystemMemory, 0x8AD3EC10, 0x0187).
// Firmware fills GNVS in before the OS starts, so ASLB is a runtime value read
// out of RAM at 0x8AD3EC10 + 0xAA; on this machine it resolves to 0x8AD13190.
//
// The obvious guesses are all wrong. MCHBAR is 0xFED19000 (from host bridge
// config at 0xE0000000+0x40) and its +0x300 block reads all zeros, which looks
// like "the feature is dead" rather than "wrong aperture"; the ABAR beside it
// at 0xFED10000 reads plausible-looking noise. Both were dead ends.
const GNVS_BASE: u64 = 0x8AD3EC10;
const ASLB_FIELD_OFFSET: u64 = 0xaa;

const HELP: &str = "\
mrsbright - internal panel backlight control (NetBSD / AppleCLCD2 eDP panel)

  mrsbright                  show current brightness, range and levels
  mrsbright get              same as above
  mrsbright set <0-100>      set brightness; snaps to the nearest step
  mrsbright set --exact <n>  set, but fail if <n> is not an available step
  mrsbright levels           list the discrete brightness steps
  mrsbright hw               read the raw Intel DCP brightness register
  mrsbright help             this text

Writes need root. This adjusts the physical panel, not the streamed image.
";

fn main() -> ExitCode {
    debug_assert_eq!(SYSCTL_NAME.to_bytes(), SYSCTL_NAME_STR.as_bytes());

    let args: Vec<String> = std::env::args().skip(1).collect();
    let (cmd, rest) = match args.split_first() {
        None => ("get", &[][..]),
        Some((c, r)) => (c.as_str(), r),
    };

    let result = match cmd {
        "get" | "show" | "status" => cmd_get(),
        "set" => cmd_set(rest),
        "levels" => cmd_levels(),
        "hw" => cmd_hw(rest),
        "help" | "--help" | "-h" => {
            print!("{}", HELP);
            return ExitCode::SUCCESS;
        }
        other => {
            // A typo is a usage error, not a statement about the hardware, so
            // it must not borrow the "not available here" exit path.
            eprintln!("mrsbright: unknown subcommand `{other}`\n");
            print!("{}", HELP);
            return ExitCode::from(1);
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mrsbright: {}", e.message);
            match e.code {
                Fail::Unsupported => {
                    eprintln!("mrsbright: backlight control is not available here");
                    ExitCode::from(2)
                }
                Fail::Error => ExitCode::from(1),
            }
        }
    }
}

enum Fail {
    Error,
    Unsupported,
}

struct Error {
    message: String,
    code: Fail,
}

fn unsupported(message: impl Into<String>) -> Error {
    Error {
        message: message.into(),
        code: Fail::Unsupported,
    }
}

fn failure(message: impl Into<String>) -> Error {
    Error {
        message: message.into(),
        code: Fail::Error,
    }
}

type Res = Result<(), Error>;
type Res2<T> = Result<T, Error>;

// ---------------------------------------------------------------------------
// Subcommands
// ---------------------------------------------------------------------------

fn cmd_get() -> Res {
    let current = read_sysctl()?;
    println!("current:  {current}/100");
    println!("range:    0-{PERCENT_MAX}");
    print!("steps:    ");
    print_levels();
    println!();
    Ok(())
}

fn cmd_levels() -> Res {
    print_levels();
    println!();
    Ok(())
}

fn cmd_set(args: &[String]) -> Res {
    let mut exact = false;
    let mut value: Option<&str> = None;
    for arg in args {
        match arg.as_str() {
            "--exact" => exact = true,
            other => value = Some(other),
        }
    }

    let raw = match value {
        Some(v) => v,
        None => {
            return Err(failure(
                "usage: mrsbright set [--exact] <0-100>".to_string(),
            ))
        }
    };

    let requested: u32 = raw
        .parse()
        .map_err(|_| failure(format!("`{raw}` is not a number")))?;
    if requested > PERCENT_MAX {
        return Err(failure(format!(
            "{requested} is out of range (0-{PERCENT_MAX})"
        )));
    }

    if exact && !LEVELS.contains(&requested) {
        return Err(failure(format!(
            "{requested} is not one of the panel's discrete steps; \
             use `mrsbright set {requested}` to snap to the nearest"
        )));
    }

    write_sysctl(requested)?;

    // The ACPI driver snaps to the nearest _BCL entry, and _BQC only returns an
    // ASL global the driver itself caches - so this is the effective level,
    // read straight back out of the driver rather than assumed.
    let after = read_sysctl()?;
    if after != requested {
        println!("mrsbright: set {requested}, panel took {after}");
    } else {
        println!("mrsbright: set {after}");
    }
    Ok(())
}

fn cmd_hw(args: &[String]) -> Res {
    let aperture = match args.first() {
        Some(a) => parse_u64(a)?,
        None => find_aperture()?,
    };

    let regs = read_dcp_registers(aperture)?;
    println!("aperture: 0x{aperture:08x}  (ASLB, from GNVS+0xaa)");
    println!(
        "ARDY:     0x{:08x}  (+0x{:x})",
        regs.ardy, DCP_ARDY - DCP_REG_BASE
    );
    println!(
        "TCHE:     0x{:08x}  (+0x{:x})  bit1 = brightness command accepted",
        regs.tche,
        DCP_TCHE - DCP_REG_BASE
    );
    println!(
        "BCLP:     0x{:08x}  (+0x{:x})",
        regs.blcp,
        DCP_BCLP - DCP_REG_BASE
    );
    println!(
        "CBLV:     0x{:08x}  (+0x{:x})  raw 0..100 level",
        regs.cblv,
        DCP_CBLV - DCP_REG_BASE
    );

    let latched = regs.blcp & BCLP_LATCH != 0;
    let level = regs.blcp & 0xff;
    if latched {
        // AINT(1, v) stored (v * 255) / 100 in the low byte.
        println!("hardware: {level}/255 = ~{}% (software control latched)", level * 100 / 255);
    } else {
        return Err(failure(format!(
            "BCLP 0x{:08x} has the software-control latch (bit 31) clear, so \
             nothing on this machine is driving panel brightness",
            regs.blcp
        )));
    }
    Ok(())
}

fn print_levels() {
    let mut first = true;
    for level in LEVELS {
        if !first {
            print!(" ");
        }
        print!("{level}");
        first = false;
    }
}

fn parse_u64(s: &str) -> Res2<u64> {
    let s = s.trim();
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => s.parse::<u64>(),
    };
    parsed.map_err(|_| failure(format!("`{s}` is not a number")))
}

// ---------------------------------------------------------------------------
// The sysctl
// ---------------------------------------------------------------------------

fn read_sysctl() -> Res2<u32> {
    let mut value: i32 = 0;
    let mut len = std::mem::size_of::<i32>();
    // SAFETY: sysctlbyname writes at most *oldlenp bytes into oldp, and both
    // point at a live i32 here.
    let rc = unsafe {
        sysctlbyname(
            SYSCTL_NAME.as_ptr(),
            &mut value as *mut i32 as *mut std::os::raw::c_void,
            &mut len,
            std::ptr::null(),
            0,
        )
    };
    if rc != 0 {
        return Err(classify_sysctl_error(std::io::Error::last_os_error()));
    }
    if len as usize != std::mem::size_of::<i32>() {
        return Err(unsupported(format!(
            "{SYSCTL_NAME_STR} is not an integer"
        )));
    }
    if !(0..=PERCENT_MAX as i32).contains(&value) {
        return Err(failure(format!(
            "{SYSCTL_NAME_STR} holds {value}, which is outside 0-{PERCENT_MAX}"
        )));
    }
    Ok(value as u32)
}

fn write_sysctl(value: u32) -> Res {
    // SAFETY: passes a pointer to a live i32 for the duration of the call.
    let rc = unsafe {
        sysctlbyname(
            SYSCTL_NAME.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &value as *const u32 as *const std::os::raw::c_void,
            std::mem::size_of::<u32>(),
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        // ENOENT here means the kernel has no ACPI video brightness node at
        // all, which is the "this hardware cannot do it" case; EPERM just
        // means we need root.
        if err.raw_os_error() == Some(libc_errno::ENOENT) {
            return Err(unsupported(format!(
                "{SYSCTL_NAME_STR} does not exist: no ACPI video backlight node"
            )));
        }
        return Err(failure(format!(
            "writing {SYSCTL_NAME_STR} failed: {err}\
             (writing the panel brightness needs root)"
        )));
    }
    Ok(())
}

fn classify_sysctl_error(err: std::io::Error) -> Error {
    if err.raw_os_error() == Some(libc_errno::ENOENT) {
        unsupported(format!(
            "{SYSCTL_NAME_STR} does not exist: this kernel exposes no ACPI video \
             backlight node, so the internal panel cannot be driven from \
             userspace on this machine"
        ))
    } else {
        failure(format!(
            "reading {SYSCTL_NAME_STR} failed: {err} (errno {})",
            err.raw_os_error().unwrap_or(0)
        ))
    }
}

mod libc_errno {
    pub const ENOENT: i32 = 2;
}

// ---------------------------------------------------------------------------
// Raw DCP register read
// ---------------------------------------------------------------------------
//
// Diagnostic only. It reads, never writes. It is here so that "the sysctl
// returned the number I asked for" can be told apart from "the hardware
// register the panel actually latches actually changed", which is the only
// way to check the ACPI path end to end from a script.

// Read ASLB out of the GNVS block the DSDT pins at a fixed physical address,
// rather than assuming any aperture. GNVS is filled in by firmware before the
// kernel is entered, so this is a runtime read, not a compile-time guess.
fn find_aperture() -> Res2<u64> {
    let at = GNVS_BASE + ASLB_FIELD_OFFSET;
    let bytes = read_phys_bytes(at, 4)?;
    let aslb = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as u64;

    if aslb == 0 || aslb == u32::MAX as u64 {
        return Err(unsupported(format!(
            "ASLB at 0x{at:x} is 0x{aslb:x}: firmware did not publish a graphics \
             aperture, so there is no DCP brightness register to read"
        )));
    }

    // Cheap sanity check: ARDY is a status bit firmware sets while the aperture
    // is usable. If it is clear, this address is not the register block and
    // every number below would be meaningless, so say so rather than print
    // confident nonsense.
    let ardy = read_phys32(aslb + DCP_ARDY)?;
    if ardy == 0 {
        return Err(failure(format!(
            "no DCP block at the aperture in ASLB (0x{aslb:x}): ARDY reads 0. \
             This address came from GNVS, so the firmware's layout has probably \
             changed; pass an explicit aperture to check"
        )));
    }
    Ok(aslb)
}

struct Dcp {
    ardy: u32,
    tche: u32,
    blcp: u32,
    cblv: u32,
}

fn read_dcp_registers(aperture: u64) -> Res2<Dcp> {
    Ok(Dcp {
        ardy: read_phys32(aperture + DCP_ARDY)?,
        tche: read_phys32(aperture + DCP_TCHE)?,
        blcp: read_phys32(aperture + DCP_BCLP)?,
        cblv: read_phys32(aperture + DCP_CBLV)?,
    })
}

fn read_phys_bytes(addr: u64, len: usize) -> Res2<[u8; 8]> {
    if len > 8 {
        return Err(failure("read_phys_bytes: at most 8 bytes"));
    }
    // ASLB sits at GNVS+0xAA, so it is not dword aligned and has to be read a
    // byte at a time out of a single mapping.
    let page = read_page(addr)?;
    let mut out = [0u8; 8];
    out[..len].copy_from_slice(&page[..len]);
    Ok(out)
}

fn read_phys32(addr: u64) -> Res2<u32> {
    let page = read_page(addr)?;
    Ok(u32::from_le_bytes([page[0], page[1], page[2], page[3]]))
}

// Copy out one page-aligned /dev/mem mapping starting at addr, then unmap it.
// Nothing is retained, so there is no window in which a stale mapping is live.
fn read_page(addr: u64) -> Res2<[u8; 4096]> {
        // Reading /dev/mem needs the kernel's memory permissions, so this is
        // root-only even though it only reads.
        const PAGE_SIZE: u64 = 4096;
        let page_base = addr & !(PAGE_SIZE - 1);
        let page_offset = (addr - page_base) as usize;

        let path = b"/dev/mem\0";
        // SAFETY: path is a NUL-terminated byte string.
        let fd = unsafe { open(path.as_ptr() as *const std::os::raw::c_char, O_RDONLY) };
        if fd < 0 {
            return Err(failure(format!(
                "cannot open /dev/mem: {} (the register read needs root)",
                std::io::Error::last_os_error()
            )));
        }

        // SAFETY: a fresh PROT_READ MAP_SHARED mapping of exactly one page.
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                PAGE_SIZE as usize,
                PROT_READ,
                MAP_SHARED,
                fd,
                page_base as i64,
            )
        };
        unsafe { close(fd) };

        if ptr as isize == -1 || ptr.is_null() {
            return Err(failure(format!(
                "cannot map physical 0x{page_base:x} from /dev/mem: {}",
                std::io::Error::last_os_error()
            )));
        }

        // SAFETY: the mapping is PAGE_SIZE bytes, so page_offset and the bytes
        // after it are all in bounds.
        let mut bytes = [0u8; 4096];
        unsafe {
            std::ptr::copy_nonoverlapping(
                ptr.add(page_offset),
                bytes.as_mut_ptr(),
                4096 - page_offset,
            );
        }
        unsafe { munmap(ptr, PAGE_SIZE as usize) };
        Ok(bytes)
}


const O_RDONLY: i32 = 0;
const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;

extern "C" {
    fn sysctlbyname(
        name: *const std::os::raw::c_char,
        oldp: *mut std::os::raw::c_void,
        oldlenp: *mut usize,
        newp: *const std::os::raw::c_void,
        newlen: usize,
    ) -> i32;
}

extern "C" {
    #[link_name = "open"]
    fn open(path: *const std::os::raw::c_char, flags: i32, ...) -> i32;
    #[link_name = "close"]
    fn close(fd: i32) -> i32;
    #[link_name = "mmap"]
    fn mmap(
        addr: *mut u8,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8;
    #[link_name = "munmap"]
    fn munmap(addr: *mut u8, len: usize) -> i32;
}
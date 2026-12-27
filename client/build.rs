// Link the edge264 static library when it is actually available.
//
// Two conditions, not one. The `edge264` cargo feature says "this build is
// allowed to use edge264"; the library directory says "and it has been built".
// Gating on both means a plain `cargo build --features edge264` on a
// workstation that has never cross-compiled it still succeeds and quietly uses
// openh264, instead of failing at link time with undefined symbols from a
// library the developer has not heard of.
//
// Emits a `has_edge264` cfg rather than erroring, and warns so the fallback is
// never silent.

/// client/native and libavcodec for PowerPC, built by image/netbsd/build-mrsd-tier3.sh, which names
/// the archives in MRS_PPC_LIBS. Without them: openh264 and the plain framebuffer.
fn powerpc() {
    println!("cargo:rerun-if-env-changed=MRS_PPC_LIBS");
    println!("cargo:rustc-check-cfg=cfg(has_avcodec)");
    let ppc = std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("powerpc");
    let Some(libs) = std::env::var("MRS_PPC_LIBS").ok().filter(|l| ppc && !l.is_empty()) else { return };
    println!("cargo:rustc-cfg=has_avcodec");
    for lib in libs.split_whitespace().chain(["-lm", "-lpthread"]) {
        println!("cargo:rustc-link-arg-bins={lib}");
        if !lib.starts_with("-l") {
            println!("cargo:rerun-if-changed={lib}");
        }
    }
}

fn main() {
    powerpc();
    println!("cargo:rerun-if-env-changed=EDGE264_LIB_DIR");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-check-cfg=cfg(has_edge264)");

    if std::env::var_os("CARGO_FEATURE_EDGE264").is_none() {
        return;
    }
    let dir = match std::env::var_os("EDGE264_LIB_DIR") {
        Some(d) => std::path::PathBuf::from(d),
        None => {
            println!(
                "cargo:warning=edge264 feature is on but EDGE264_LIB_DIR is unset, so the \
                 edge264 backend is compiled out and openh264 is used. Set EDGE264_LIB_DIR \
                 to a built libedge264.a to enable it. image/netbsd/build-mrsd.sh does this."
            );
            return;
        }
    };
    let lib = dir.join("libedge264.a");
    if !lib.exists() {
        println!(
            "cargo:warning=EDGE264_LIB_DIR={} does not contain libedge264.a, so the \
             edge264 backend is compiled out and openh264 is used.",
            dir.display()
        );
        return;
    }
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=edge264");
    // edge264 is built with pthreads; the NetBSD static link wants it named.
    println!("cargo:rustc-link-lib=dylib=pthread");
    println!("cargo:rustc-cfg=has_edge264");

    // And again, as a raw link argument, for the binaries.
    //
    // `cargo:rustc-link-lib` is attached to the target that owns the build
    // script - here the `mrs_client` lib - and `mrsd` does not link that lib: it
    // declares its own `mod decoder;` tree from src/main.rs. So the bins
    // received the `-L` search path and the `has_edge264` cfg (both of which
    // propagate) but not the `-ledge264`, and failed to link with undefined
    // edge264_alloc/free/decode_NAL/get_frame while the build script output
    // plainly contained the directive.
    println!("cargo:rustc-link-arg-bins=-ledge264");
    // edge264's runtime dispatch calls __builtin_cpu_init/__builtin_cpu_supports,
    // which clang lowers to __cpu_model and __cpu_indicator_init. Those live in
    // the static libgcc (cpuinfo.o), not in libgcc_s.so, so name the archive.
    // Only there: a host build (e264check on the Mac) has no such archive and no need of it.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("netbsd") {
        println!("cargo:rustc-link-arg-bins=-l:libgcc.a");
    }
    println!("cargo:rustc-link-arg-bins=-lpthread");
}

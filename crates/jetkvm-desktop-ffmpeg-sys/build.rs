//! Builds the static FFmpeg that `build-ffmpeg.sh` pins, unless an earlier build left it in the
//! cache, then generates its bindings and links it.
//!
//! A built FFmpeg is kept under `$JETKVM_DESKTOP_FFMPEG_CACHE/<target>/<key>`, which
//! `.cargo/config.toml` points into `target/ffmpeg`, or under `OUT_DIR` without the variable.
//! The key hashes the recipe, the target and the target's C compiler, so a changed recipe or a
//! compiler for another C library gets a prefix of its own, and a prefix never changes once built.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bindgen::callbacks::{IntKind, ParseCallbacks};
use color_eyre::eyre::{self, WrapErr as _};

/// Names the directory that keeps each FFmpeg built, across builds.
const CACHE: &str = "JETKVM_DESKTOP_FFMPEG_CACHE";

fn main() -> eyre::Result<()> {
    println!("cargo::rerun-if-changed=build-ffmpeg.sh");
    println!("cargo::rerun-if-changed=wrapper.h");
    println!("cargo::rerun-if-env-changed={CACHE}");
    // FFmpeg is a dependency on Linux and Windows alone; elsewhere the crate is empty.
    let os = env::var("CARGO_CFG_TARGET_OS")?;
    if os != "linux" && os != "windows" {
        return Ok(());
    }

    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let target = env::var("TARGET")?;
    let recipe = manifest.join("build-ffmpeg.sh");

    // The C tools Cargo uses, which honor `CC_<target>` and its kin: the system's for a build
    // on this machine, cargo-zigbuild's zig for a release.
    // Without the flags `cc` adds for the profile, so debug and release share one FFmpeg.
    let mut build = cc::Build::new();
    build.no_default_flags(true);
    let compiler = command_line(&build.get_compiler().to_command());
    let archiver = command_line(&build.get_archiver());
    let ranlib = command_line(&build.get_ranlib());
    let host_compiler = command_line(
        &cc::Build::new()
            .no_default_flags(true)
            .target(&env::var("HOST")?)
            .get_compiler()
            .to_command(),
    );

    let mut hasher = DefaultHasher::new();
    fs::read(&recipe)?.hash(&mut hasher);
    target.hash(&mut hasher);
    compiler.hash(&mut hasher);
    let key = format!("{:016x}", hasher.finish());
    let cache = env::var_os(CACHE).map_or_else(|| out.join("ffmpeg"), PathBuf::from);
    let prefix = cache.join(&target).join(key);

    if !prefix.is_dir() {
        let status = Command::new("sh")
            .arg(shell_path(&recipe))
            .arg(&os)
            .arg(env::var("CARGO_CFG_TARGET_ARCH")?)
            .arg(shell_path(&prefix))
            .env("CC", &compiler)
            .env("AR", &archiver)
            .env("RANLIB", &ranlib)
            .env("HOST_CC", &host_compiler)
            // As many jobs as Cargo runs at once: Cargo's jobserver is a named semaphore on
            // Windows, which the POSIX make of MSYS2 cannot take part in.
            .env("MAKEFLAGS", format!("-j{}", env::var("NUM_JOBS")?))
            // The recipe's output goes to stderr, so no line of it is read as a Cargo directive.
            .stdout(Stdio::from(io::stderr()))
            .status()
            .wrap_err("running build-ffmpeg.sh")?;
        eyre::ensure!(status.success(), "build-ffmpeg.sh failed: {status}");
    }
    // A prefix never changes once built, but it may be removed, which has to build it anew.
    println!("cargo::rerun-if-changed={}", prefix.display());

    generate_bindings(&manifest, &prefix, &out, &os)?;

    println!(
        "cargo::rustc-link-search=native={}",
        prefix.join("lib").display()
    );
    println!("cargo::rustc-link-lib=static=avcodec");
    println!("cargo::rustc-link-lib=static=avutil");
    if os == "linux" {
        // The stubs come after FFmpeg, whose calls into libva they resolve.
        println!("cargo::rustc-link-lib=static=va_stubs");
    } else {
        // FFmpeg's random seed comes from bcrypt; its other Windows calls are kernel32's, which
        // every Windows binary links.
        println!("cargo::rustc-link-lib=bcrypt");
    }
    Ok(())
}

/// Returns `path` as the recipe's shell takes it: on a Windows machine MSYS2's, which reads a
/// backslash as an escape.
fn shell_path(path: &Path) -> String {
    let path = path.display().to_string();
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path
    }
}

/// Returns the command line `command` runs, which the recipe and FFmpeg's `configure` split into
/// words.
///
/// `cc` splits `CC`, `CFLAGS` and their kin at whitespace, so an argument holds a space only
/// under its `CC_SHELL_ESCAPED_FLAGS`, which this does not carry through.
fn command_line(command: &Command) -> OsString {
    let mut line = command.get_program().to_os_string();
    for arg in command.get_args() {
        line.push(" ");
        line.push(arg);
    }
    line
}

/// Writes the bindings for `wrapper.h` against the FFmpeg in `prefix` to `out/bindings.rs`.
///
/// For a cross target, bindgen passes `TARGET` to clang, or for Windows clang's name of the
/// MinGW target, and cargo-zigbuild adds its libc's headers through
/// `BINDGEN_EXTRA_CLANG_ARGS_<target>`, which bindgen's Cargo callbacks make the build script
/// rerun on.
fn generate_bindings(manifest: &Path, prefix: &Path, out: &Path, os: &str) -> eyre::Result<()> {
    let mut builder = bindgen::Builder::default();
    if os == "windows" {
        // Clang's name for a MinGW target, which knows no `gnullvm` that Rust's names carry.
        builder = builder.clang_arg(format!(
            "--target={}-w64-mingw32",
            env::var("CARGO_CFG_TARGET_ARCH")?
        ));
    }
    builder
        .header(manifest.join("wrapper.h").display().to_string())
        .clang_arg(format!("-I{}", prefix.join("include").display()))
        // Vulkan's non-dispatchable handles as the `u64`s `ash` takes, which on 64-bit targets
        // have the pointers' layout.
        .clang_arg("-DVK_USE_64_BIT_PTR_DEFINES=0")
        .allowlist_item("av_.*|avcodec_.*|AV.*|FF_.*|EAGAIN")
        // Only the enums `jetkvm-desktop-video` matches on become Rust enums, which is sound
        // because the pinned FFmpeg writes only the values its headers declare.
        // Every other enum stays an integer, as flag sets such as Vulkan's must.
        .rustified_enum(
            "AVChromaLocation|AVCodecID|AVColorRange|AVColorSpace|AVHWDeviceType|AVPixelFormat",
        )
        .prepend_enum_name(false)
        // FFmpeg's comments would become doc comments, whose indented text rustdoc runs as
        // examples.
        .generate_comments(false)
        .wrap_unsafe_ops(true)
        .parse_callbacks(Box::new(IntMacros))
        .parse_callbacks(Box::new(
            bindgen::CargoCallbacks::new().rerun_on_header_files(false),
        ))
        .generate()
        .wrap_err("generating FFmpeg's bindings")?
        .write_to_file(out.join("bindings.rs"))
        .wrap_err("writing FFmpeg's bindings")
}

/// Types FFmpeg's integer macros as the fields they are combined with: `int`, except the
/// codec flags, which FFmpeg defines as unsigned.
#[derive(Debug)]
struct IntMacros;

impl ParseCallbacks for IntMacros {
    fn int_macro(&self, name: &str, value: i64) -> Option<IntKind> {
        i32::try_from(value).ok().map(|_| {
            if name.starts_with("AV_CODEC_FLAG_") {
                IntKind::UInt
            } else {
                IntKind::Int
            }
        })
    }
}

//! With the `embed-guest` feature on a macOS target, the binary carries the VM's guest
//! files: this script checks that they are for the target's CPU, and names their directory
//! and an id for them, which `src/macos/embedded.rs` uses. With `embed-linux` on a Windows
//! target, podbag.exe carries the static Linux podbag for its WSL distribution
//! (`PODBAG_LINUX_BIN`).

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PODBAG_GUEST_DIR");
    println!("cargo:rerun-if-env-changed=PODBAG_LINUX_BIN");
    println!("cargo:rustc-check-cfg=cfg(embedded_swarmkit)");
    println!("cargo:rerun-if-env-changed=PODBAG_SWARMKIT_EMBED");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
        && let Some(path) = swarmkit_binary()
    {
        let bin = std::fs::canonicalize(path).expect("cannot read PODBAG_SWARMKIT_EMBED");
        println!("cargo:rerun-if-changed={}", bin.display());
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        std::fs::read(&bin)
            .expect("cannot read SwarmKit binary")
            .hash(&mut hash);
        println!("cargo:rustc-env=PODBAG_SWARMKIT_ID={:016x}", hash.finish());
        println!("cargo:rustc-env=PODBAG_SWARMKIT_EMBED={}", bin.display());
        println!("cargo:rustc-cfg=embedded_swarmkit");
    }
    let windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");
    if windows && std::env::var_os("CARGO_FEATURE_EMBED_LINUX").is_some() {
        let bin = std::env::var("PODBAG_LINUX_BIN").unwrap_or_else(|_| {
            panic!("embed-linux: set PODBAG_LINUX_BIN to a static Linux podbag for this CPU")
        });
        let bin = std::fs::canonicalize(&bin)
            .unwrap_or_else(|e| panic!("embed-linux: cannot read {bin}: {e}"));
        println!("cargo:rerun-if-changed={}", bin.display());
        println!("cargo:rustc-env=PODBAG_LINUX_BIN={}", bin.display());
    }
    let embed = std::env::var_os("CARGO_FEATURE_EMBED_GUEST").is_some();
    let macos = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos");
    if !embed || !macos {
        return;
    }
    let dir = std::env::var_os("PODBAG_GUEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("target/vm")
        });
    // The VM runs a guest of the Mac's own CPU. build-guest.sh writes the guest's CPU to
    // `arch`; guests from before it are arm64.
    let arch_file = dir.join("arch");
    println!("cargo:rerun-if-changed={}", arch_file.display());
    let guest_arch = std::fs::read_to_string(&arch_file).unwrap_or_else(|_| "aarch64".into());
    let guest_arch = guest_arch.trim();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    if guest_arch != target_arch {
        panic!(
            "embed-guest: the guest in {} is for {guest_arch}, and this build is for \
             {target_arch}; build the guest on {target_arch} Linux, or set PODBAG_GUEST_DIR",
            dir.display()
        );
    }
    // FNV-1a over the files' names and bytes: a new guest gets a directory of its own.
    let mut id: u64 = 0xcbf2_9ce4_8422_2325;
    for name in ["Image.zst", "initramfs.gz", "disk.zst"] {
        let path = dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = std::fs::read(&path).unwrap_or_else(|e| {
            panic!(
                "embed-guest: cannot read {}: {e}; build the guest first: \
                 dev/vm.sh run dev/macos/build-guest.sh",
                path.display()
            )
        });
        for b in name.bytes().chain(bytes) {
            id ^= u64::from(b);
            id = id.wrapping_mul(0x0100_0000_01b3);
        }
    }
    println!("cargo:rustc-env=PODBAG_GUEST_DIR={}", dir.display());
    println!("cargo:rustc-env=PODBAG_GUEST_ID={id:016x}");
}

fn swarmkit_binary() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PODBAG_SWARMKIT_EMBED") {
        return Some(path.into());
    }
    std::env::var_os("CARGO_FEATURE_EMBED_SWARMKIT")?;
    println!("cargo:rerun-if-changed=swarmkit");
    println!("cargo:rerun-if-changed=dev/ci/build-swarmkit.sh");
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let goarch = match arch.as_str() {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        "x86" => "386",
        "powerpc64" if std::env::var("CARGO_CFG_TARGET_ENDIAN").as_deref() == Ok("little") => {
            "ppc64le"
        }
        "powerpc64" => "ppc64",
        other => other,
    };
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("podbag-swarmkit");
    let status = std::process::Command::new("sh")
        .arg("dev/ci/build-swarmkit.sh")
        .arg(&out)
        .env("GOOS", "linux")
        .env("GOARCH", goarch)
        .status()
        .expect("cannot start the SwarmKit build script");
    assert!(
        status.success(),
        "could not build the embedded SwarmKit node"
    );
    Some(out)
}

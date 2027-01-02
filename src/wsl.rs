//! What podbag on Windows needs that can be built and tested anywhere: the files of its
//! WSL2 distribution, Windows paths as WSL sees them, and what `wsl.exe` prints.
//!
//! On Windows, podbag.exe keeps a WSL2 distribution of its own, `podbag`, whose only
//! program is the Linux engine; every command runs there with `wsl.exe --exec`.

use std::io;
#[cfg(unix)]
use std::io::{Read, Write};
#[cfg(unix)]
use std::path::Path;

/// The name of podbag's WSL distribution.
pub const DISTRO: &str = "podbag";
/// Where the Linux engine lives in the distribution.
pub const ENGINE: &str = "/usr/local/bin/podbag";
/// The executable path WSL init uses to mount Windows drives.
const DRIVE_MOUNT: &str = "/bin/mount";
pub const INSTALL_DRIVE_MOUNT: &str = "__wsl-install-drive-mount";
pub const IDLE_PROBE: &str = "__wsl-idle-probe";
pub const KEEPALIVE: &str = "__wsl-keepalive";
pub const COMMAND_ENV: &str = "PODBAG_WSL_COMMAND";
pub const OBSERVER_READY: u8 = 1;

/// The private distribution that podbag.exe creates for its Linux engine.
pub fn managed_engine() -> bool {
    #[cfg(target_os = "linux")]
    {
        static MANAGED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *MANAGED.get_or_init(|| {
            std::fs::read_to_string("/etc/os-release")
                .is_ok_and(|text| text.lines().any(|line| line.trim() == "ID=podbag"))
        })
    }
    #[cfg(not(target_os = "linux"))]
    false
}

#[cfg(target_os = "linux")]
fn work_lock() -> io::Result<std::fs::File> {
    crate::idle::lock_file(Path::new("/run/podbag-wsl-work.lock"))
}

/// A forwarded CLI operation or an API request protects the guest until it is done.
#[cfg(target_os = "linux")]
pub fn protect_work() -> io::Result<std::fs::File> {
    let file = work_lock()?;
    file.lock_shared()?;
    Ok(file)
}

/// Tell the Windows monitor that it can terminate the distribution. Keep the work
/// lock until the monitor terminates WSL or closes the pipe to cancel the stop.
#[cfg(target_os = "linux")]
pub fn idle_probe() -> io::Result<()> {
    let lock = work_lock()?;
    lock.try_lock()?;
    let dirs = crate::paths::dirs().map_err(io::Error::other)?;
    if crate::idle::workloads_busy(&dirs) {
        return Ok(());
    }
    keepalive()
}

/// A host-owned WSL connection keeps the distribution alive even while Podbag's
/// detached Linux processes have no other Windows client. Closing stdin releases it.
#[cfg(target_os = "linux")]
pub fn keepalive() -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(&[OBSERVER_READY])?;
    stdout.flush()?;
    let _ = io::stdin().read(&mut [0]);
    Ok(())
}

/// The distribution's /etc/wsl.conf: no systemd, no Windows programs or PATH inside, and
/// the Windows drives under /mnt for the paths of `-v`.
const WSL_CONF: &str = "\
[boot]
systemd = false

[automount]
enabled = true
root = /mnt/
mountFsTab = false

[interop]
enabled = false
appendWindowsPath = false

[network]
hostname = podbag
generateHosts = true
generateResolvConf = true

[user]
default = root
";

/// The distribution's root file system as a tar archive: the Linux engine and the few
/// files WSL reads.
pub fn distro_tar(engine: &[u8], version: &str) -> io::Result<Vec<u8>> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, mode) in [
        ("bin", 0o755),
        ("dev", 0o755),
        ("etc", 0o755),
        ("home", 0o755),
        ("mnt", 0o755),
        ("opt", 0o755),
        ("proc", 0o555),
        ("root", 0o700),
        ("run", 0o755),
        ("sys", 0o555),
        ("tmp", 0o1777),
        ("usr", 0o755),
        ("usr/local", 0o755),
        ("usr/local/bin", 0o755),
        ("var", 0o755),
        ("var/lib", 0o755),
        ("var/log", 0o755),
        ("var/tmp", 0o1777),
    ] {
        append(&mut b, tar::EntryType::Directory, path, mode, &[])?;
    }
    let os_release =
        format!("NAME=podbag\nID=podbag\nVERSION_ID={version}\nPRETTY_NAME=\"podbag {version}\"\n");
    let passwd = format!("root:x:0:0:root:/root:{ENGINE}\n");
    for (path, data) in [
        ("etc/group", "root:x:0:\n".as_bytes()),
        ("etc/os-release", os_release.as_bytes()),
        ("etc/passwd", passwd.as_bytes()),
        ("etc/wsl.conf", WSL_CONF.as_bytes()),
    ] {
        append(&mut b, tar::EntryType::Regular, path, 0o644, data)?;
    }
    append(&mut b, tar::EntryType::Regular, &ENGINE[1..], 0o755, engine)?;
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_mode(0o777);
    h.set_uid(0);
    h.set_gid(0);
    h.set_size(0);
    b.append_link(&mut h, &DRIVE_MOUNT[1..], ENGINE)?;
    b.into_inner()
}

fn append(
    b: &mut tar::Builder<Vec<u8>>,
    kind: tar::EntryType,
    path: &str,
    mode: u32,
    data: &[u8],
) -> io::Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_mode(mode);
    h.set_uid(0);
    h.set_gid(0);
    h.set_size(data.len() as u64);
    b.append_data(&mut h, path, data)
}

#[cfg(target_os = "linux")]
pub fn drive_mount_command(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Option<io::Result<()>> {
    use std::ffi::OsStr;
    let program = args.next()?;
    if Path::new(&program)
        .file_name()
        .is_some_and(|name| name == "mount")
    {
        let args = args.map(|arg| {
            arg.into_string().map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "invalid WSL mount argument")
            })
        });
        return Some(
            args.collect::<io::Result<Vec<_>>>()
                .and_then(|args| mount_drive(args.into_iter())),
        );
    }
    if args.next().as_deref() == Some(OsStr::new(INSTALL_DRIVE_MOUNT)) && args.next().is_none() {
        return Some(add_drive_mount(Path::new(DRIVE_MOUNT)));
    }
    None
}

#[cfg(target_os = "linux")]
fn add_drive_mount(path: &Path) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match std::os::unix::fs::symlink(ENGINE, path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

// WSL starts the mount command with inherited 9P descriptors. Pass them to the
// kernel unchanged, rather than launching another process or looking up a device.
#[cfg(target_os = "linux")]
fn mount_drive(args: impl Iterator<Item = String>) -> io::Result<()> {
    use std::ffi::CString;
    let (source, target, flags, data) = drive_mount_args(args)?;
    let (source, target, data) = (
        CString::new(source)?,
        CString::new(target)?,
        CString::new(data)?,
    );
    // SAFETY: each pointer refers to a live NUL-terminated string for the syscall.
    let status = unsafe {
        libc::mount(
            source.as_ptr(),
            target.as_ptr(),
            c"9p".as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn drive_mount_args(
    mut args: impl Iterator<Item = String>,
) -> io::Result<(String, String, libc::c_ulong, String)> {
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, "expected a WSL 9P drive mount");
    let mut kind = None;
    let mut options = None;
    let mut paths = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-a" | "-i" => {}
            "-t" if kind.is_none() => kind = args.next(),
            "-o" if options.is_none() => options = args.next(),
            _ if !arg.starts_with('-') && paths.len() < 2 => paths.push(arg),
            _ => return Err(usage()),
        }
    }
    let [source, target]: [String; 2] = paths.try_into().map_err(|_| usage())?;
    let [letter, b':', b'\\'] = source.as_bytes() else {
        return Err(usage());
    };
    if !letter.is_ascii_alphabetic()
        || target != format!("/mnt/{}", char::from(letter.to_ascii_lowercase()))
        || kind.as_deref() != Some("9p")
    {
        return Err(usage());
    }
    let options = options.ok_or_else(usage)?;
    let options: Vec<_> = options.split(',').collect();
    if !options.contains(&"trans=fd")
        || !options
            .iter()
            .any(|option| option.starts_with("aname=drvfs;"))
    {
        return Err(usage());
    }
    let mut flags = 0;
    let mut data = Vec::new();
    for option in options {
        match option {
            "ro" => flags |= libc::MS_RDONLY,
            "rw" => flags &= !libc::MS_RDONLY,
            "nosuid" => flags |= libc::MS_NOSUID,
            "nodev" => flags |= libc::MS_NODEV,
            "noexec" => flags |= libc::MS_NOEXEC,
            "noatime" => flags |= libc::MS_NOATIME,
            "nodiratime" => flags |= libc::MS_NODIRATIME,
            "relatime" => flags |= libc::MS_RELATIME,
            "strictatime" => flags |= libc::MS_STRICTATIME,
            _ => data.push(option),
        }
    }
    Ok((source, target, flags, data.join(",")))
}

#[cfg(all(test, target_os = "linux"))]
mod drive_mount_tests {
    use super::*;

    #[test]
    fn passes_wsl_fds_and_drvfs_data_to_the_kernel() {
        let options = r"msize=65536,trans=fd,rfdno=5,wfdno=5,cache=mmap,noatime,aname=drvfs;path=C:\;uid=0;gid=0;symlinkroot=/mnt/";
        let args = ["-a", "-i", "-t", "9p", r"C:\", "/mnt/c", "-o", options];
        let (source, target, flags, data) =
            drive_mount_args(args.into_iter().map(String::from)).unwrap();
        assert_eq!(source, r"C:\");
        assert_eq!(target, "/mnt/c");
        assert_eq!(flags, libc::MS_NOATIME);
        assert_eq!(data, options.replace("noatime,", ""));
        let mut bad = args;
        bad[5] = "/mnt/d";
        assert!(drive_mount_args(bad.into_iter().map(String::from)).is_err());
    }

    #[test]
    fn migration_preserves_an_existing_mount_program() {
        let root = tempfile::tempdir().unwrap();
        let mount = root.path().join("bin/mount");
        add_drive_mount(&mount).unwrap();
        assert_eq!(std::fs::read_link(&mount).unwrap(), Path::new(ENGINE));
        std::fs::remove_file(&mount).unwrap();
        std::fs::write(&mount, b"existing mount").unwrap();
        add_drive_mount(&mount).unwrap();
        assert_eq!(std::fs::read(mount).unwrap(), b"existing mount");
    }
}

/// A Windows path as WSL sees it: `C:\Users\me` is `/mnt/c/Users/me`. A relative path
/// keeps its place (the engine starts in the Windows working directory), with `/` for
/// `\`; a Linux path (`/data`) is one in the distribution. Network paths
/// (`\\server\share`) have no WSL form.
pub fn wsl_path(path: &str) -> Result<String, String> {
    if path.starts_with(r"\\") || path.starts_with("//") {
        return Err(format!(
            "{path}: network paths cannot be used; copy the files to a drive first"
        ));
    }
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() == 2 || (b[2] != b'\\' && b[2] != b'/') {
            return Err(format!(
                "{path}: give the full path, as in {}\\{}",
                &path[..2],
                &path[2..]
            ));
        }
        let rest = path[2..].replace('\\', "/");
        return Ok(format!(
            "/mnt/{}{}",
            char::from(b[0]).to_ascii_lowercase(),
            rest.trim_end_matches('/')
        ));
    }
    Ok(path.replace('\\', "/"))
}

pub(crate) fn is_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// `-v SOURCE:TARGET[:OPTIONS]` with a Windows source as WSL sees it. Named volumes
/// (`data:/data`) and paths in the distribution stay as they are.
pub fn wsl_volume(spec: &str) -> Result<String, String> {
    let drive = is_drive_path(spec);
    // The source ends at the first ':' after the drive's.
    let from = if drive { 2 } else { 0 };
    let Some(end) = spec[from..].find(':').map(|i| i + from) else {
        return if drive || spec.contains('\\') {
            Err(format!(
                "{spec}: give a place in the container too, as in {spec}:/data"
            ))
        } else {
            // `-v /dir`: an anonymous volume at /dir.
            Ok(spec.to_string())
        };
    };
    let source = &spec[..end];
    if !(drive || source.starts_with('.') || source.contains(['\\', '/'])) {
        return Ok(spec.to_string());
    }
    Ok(format!("{}{}", wsl_path(source)?, &spec[end..]))
}

/// The names in what `wsl.exe --list --quiet` prints.
pub fn distro_names(output: &[u8]) -> Vec<String> {
    decode(output)
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// What `wsl.exe` prints, as text: UTF-16LE (older WSL) or UTF-8 (with `WSL_UTF8=1`).
pub fn decode(output: &[u8]) -> String {
    let nuls = output
        .iter()
        .skip(1)
        .step_by(2)
        .filter(|&&b| b == 0)
        .count();
    let text = if output.len() % 2 == 0 && nuls * 4 > output.len() {
        let units: Vec<u16> = output
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).into_owned()
    };
    text.trim_start_matches('\u{feff}').replace('\0', "")
}

/// Replace the engine at `dest` with one read from `input` (`podbag __install-self`, which
/// podbag.exe runs in its distribution when its version changes). The new program is
/// written beside the old one and renamed over it: running containers keep theirs.
#[cfg(unix)]
pub fn install_self(dest: &Path, input: &mut impl Read) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut bytes = Vec::new();
    input.read_to_end(&mut bytes)?;
    if !bytes.starts_with(b"\x7fELF") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the input is not a Linux program",
        ));
    }
    let tmp = dest.with_extension("new");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&tmp)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, dest)
}

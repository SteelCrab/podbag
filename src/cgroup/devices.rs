//! Which devices a root-mode container may open. cgroup v2 has no `devices.*` files: the
//! rules are a BPF program attached to the container's group, as runc and crun do.
//!
//! The rules are runc's defaults, which Docker uses: any device node may be made (`mknod`),
//! and only these may be read or written: /dev/null, zero, full, random, urandom, tty,
//! ptmx, the terminals in /dev/pts, and /dev/net/tun. Without them a container that holds
//! CAP_MKNOD (one of Docker's default capabilities) could make a node for the host's disk
//! and read it. Rootless containers need none of this: the kernel refuses device nodes to
//! a user namespace.

use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

const BPF_PROG_LOAD: libc::c_long = 5;
const BPF_PROG_ATTACH: libc::c_long = 8;
const BPF_PROG_TYPE_CGROUP_DEVICE: u32 = 15;
const BPF_CGROUP_DEVICE: u32 = 6;
/// Groups below may add programs of their own; every one must allow an access.
const BPF_F_ALLOW_MULTI: u32 = 2;

/// Both types (a rule's `a`): no access carries this type.
const ANY: i32 = 0;
const BLOCK: i32 = 1;
const CHAR: i32 = 2;
const MKNOD: i32 = 1;
const READ: i32 = 2;
const WRITE: i32 = 4;
const ALL: i32 = MKNOD | READ | WRITE;

/// A device rule: its type, major and minor (None: any), and the accesses it allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule(i32, Option<i32>, Option<i32>, i32);

impl Rule {
    /// A rule for one device node: a block or character device, and the access it allows
    /// as `r`, `w` and `m` (make the node).
    pub fn device(block: bool, major: u32, minor: u32, access: &str) -> Rule {
        Rule(
            if block { BLOCK } else { CHAR },
            Some(major as i32),
            Some(minor as i32),
            access_bits(access),
        )
    }
}

impl From<&crate::spec::DeviceRule> for Rule {
    /// A rule the user wrote (`--device-cgroup-rule`): a type or both, and numbers or any.
    fn from(rule: &crate::spec::DeviceRule) -> Rule {
        let kind = match rule.kind {
            'b' => BLOCK,
            'c' => CHAR,
            _ => ANY,
        };
        let number = |n: Option<u32>| n.map(|n| n as i32);
        Rule(
            kind,
            number(rule.major),
            number(rule.minor),
            access_bits(&rule.access),
        )
    }
}

/// `r`, `w` and `m` as the bits of an access.
fn access_bits(access: &str) -> i32 {
    access.chars().fold(0, |bits, c| {
        bits | match c {
            'r' => READ,
            'w' => WRITE,
            'm' => MKNOD,
            _ => 0,
        }
    })
}

impl Rule {
    /// The rule as an entry of an OCI runtime's `linux.resources.devices`.
    pub fn oci(&self) -> serde_json::Value {
        let Rule(kind, major, minor, allowed) = *self;
        let kind = match kind {
            CHAR => "c",
            BLOCK => "b",
            _ => "a",
        };
        let access: String = [(READ, 'r'), (WRITE, 'w'), (MKNOD, 'm')]
            .iter()
            .filter(|(bit, _)| allowed & bit != 0)
            .map(|(_, c)| *c)
            .collect();
        let mut rule = serde_json::json!({"allow": true, "type": kind, "access": access});
        if let Some(major) = major {
            rule["major"] = major.into();
        }
        if let Some(minor) = minor {
            rule["minor"] = minor.into();
        }
        rule
    }
}

const RULES: &[Rule] = &[
    Rule(CHAR, None, None, MKNOD),
    Rule(BLOCK, None, None, MKNOD),
    Rule(CHAR, Some(1), Some(3), ALL),    // null
    Rule(CHAR, Some(1), Some(5), ALL),    // zero
    Rule(CHAR, Some(1), Some(7), ALL),    // full
    Rule(CHAR, Some(1), Some(8), ALL),    // random
    Rule(CHAR, Some(1), Some(9), ALL),    // urandom
    Rule(CHAR, Some(5), Some(0), ALL),    // tty
    Rule(CHAR, Some(5), Some(2), ALL),    // ptmx
    Rule(CHAR, Some(136), None, ALL),     // pts/*
    Rule(CHAR, Some(10), Some(200), ALL), // net/tun
];

/// One BPF instruction (`struct bpf_insn`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Insn {
    code: u8,
    /// dst_reg in the low four bits, src_reg in the high four (little-endian bitfields).
    regs: u8,
    off: i16,
    imm: i32,
}

const LDX_W: u8 = 0x61; // BPF_LDX | BPF_MEM | BPF_W
const AND32_K: u8 = 0x54; // BPF_ALU | BPF_AND | BPF_K
const RSH32_K: u8 = 0x74; // BPF_ALU | BPF_RSH | BPF_K
const MOV32_X: u8 = 0xbc; // BPF_ALU | BPF_MOV | BPF_X
const MOV32_K: u8 = 0xb4; // BPF_ALU | BPF_MOV | BPF_K
const JNE_K: u8 = 0x55; // BPF_JMP | BPF_JNE | BPF_K
const JNE_X: u8 = 0x5d; // BPF_JMP | BPF_JNE | BPF_X
const EXIT: u8 = 0x95; // BPF_JMP | BPF_EXIT

fn insn(code: u8, dst: u8, src: u8, off: i16, imm: i32) -> Insn {
    #[cfg(target_endian = "little")]
    let regs = (src << 4) | (dst & 0x0f);
    #[cfg(target_endian = "big")]
    let regs = (dst << 4) | (src & 0x0f);
    Insn {
        code,
        regs,
        off,
        imm,
    }
}

/// The program: allow when a rule matches, refuse otherwise. Its input is
/// `struct bpf_cgroup_dev_ctx { u32 access_type; u32 major; u32 minor; }`, where
/// `access_type` holds the access in its high 16 bits and the device type in the low ones.
fn program(extra: &[Rule]) -> Vec<Insn> {
    let mut p = vec![
        insn(LDX_W, 2, 1, 0, 0),        // r2 = access_type
        insn(AND32_K, 2, 0, 0, 0xffff), // r2 = type
        insn(LDX_W, 3, 1, 0, 0),        // r3 = access_type
        insn(RSH32_K, 3, 0, 0, 16),     // r3 = access
        insn(LDX_W, 4, 1, 4, 0),        // r4 = major
        insn(LDX_W, 5, 1, 8, 0),        // r5 = minor
    ];
    for &Rule(kind, major, minor, access) in RULES.iter().chain(extra) {
        let mut block = Vec::new();
        if kind != ANY {
            block.push(insn(JNE_K, 2, 0, 0, kind));
        }
        if access != ALL {
            // Allowed when every access asked for is in the rule's.
            block.push(insn(MOV32_X, 1, 3, 0, 0));
            block.push(insn(AND32_K, 1, 0, 0, access));
            block.push(insn(JNE_X, 1, 3, 0, 0));
        }
        if let Some(m) = major {
            block.push(insn(JNE_K, 4, 0, 0, m));
        }
        if let Some(m) = minor {
            block.push(insn(JNE_K, 5, 0, 0, m));
        }
        block.push(insn(MOV32_K, 0, 0, 0, 1));
        block.push(insn(EXIT, 0, 0, 0, 0));
        // A mismatch goes to the first instruction after the block.
        let len = block.len();
        for (i, ins) in block.iter_mut().enumerate() {
            if ins.code == JNE_K || ins.code == JNE_X {
                ins.off = (len - i - 1) as i16;
            }
        }
        p.extend(block);
    }
    p.push(insn(MOV32_K, 0, 0, 0, 0));
    p.push(insn(EXIT, 0, 0, 0, 0));
    p
}

/// `union bpf_attr` for BPF_PROG_LOAD, up to `expected_attach_type`.
#[repr(C)]
struct ProgLoad {
    prog_type: u32,
    insn_cnt: u32,
    insns: u64,
    license: u64,
    log_level: u32,
    log_size: u32,
    log_buf: u64,
    kern_version: u32,
    prog_flags: u32,
    prog_name: [u8; 16],
    prog_ifindex: u32,
    expected_attach_type: u32,
}

/// `union bpf_attr` for BPF_PROG_ATTACH, up to `replace_bpf_fd`.
#[repr(C)]
struct ProgAttach {
    target_fd: u32,
    attach_bpf_fd: u32,
    attach_type: u32,
    attach_flags: u32,
    replace_bpf_fd: u32,
}

/// The program's name, as `bpf_attr.prog_name` holds it: NUL-terminated, 16 bytes.
fn prog_name() -> [u8; 16] {
    const NAME: &[u8] = b"podbag_devices";
    let mut name = [0u8; 16];
    name[..NAME.len()].copy_from_slice(NAME);
    name
}

/// The rules for the devices a container was given, from their host nodes as they are now,
/// then the rules the user wrote.
pub fn device_rules(
    devices: &[crate::spec::Device],
    written: &[crate::spec::DeviceRule],
) -> crate::Result<Vec<Rule>> {
    use rustix::fs::FileType;
    let mapped = devices
        .iter()
        .map(|d| {
            let bad = |why: String| {
                crate::Error::new(
                    crate::ErrorKind::InvalidInput,
                    format!("cannot give the container the device {}", d.host),
                    why,
                    "give the path of a device node on the host",
                )
            };
            let st = rustix::fs::stat(d.host.as_str()).map_err(|e| bad(e.to_string()))?;
            let block = match FileType::from_raw_mode(st.st_mode) {
                FileType::BlockDevice => true,
                FileType::CharacterDevice => false,
                _ => return Err(bad("it is not a device node".into())),
            };
            Ok(Rule::device(
                block,
                rustix::fs::major(st.st_rdev),
                rustix::fs::minor(st.st_rdev),
                &d.access,
            ))
        })
        .collect::<crate::Result<Vec<Rule>>>()?;
    Ok(mapped
        .into_iter()
        .chain(written.iter().map(Rule::from))
        .collect())
}

/// Attach the device rules to the cgroup open at `group`. They hold for every process
/// that enters it or a group below it, until the group is removed.
/// `extra` allows further devices (the ones a container was given).
pub fn restrict(group: BorrowedFd<'_>, extra: &[Rule]) -> std::io::Result<()> {
    let insns = program(extra);
    let license = c"Apache";
    let name = prog_name();
    let load = ProgLoad {
        prog_type: BPF_PROG_TYPE_CGROUP_DEVICE,
        insn_cnt: insns.len() as u32,
        insns: insns.as_ptr() as u64,
        license: license.as_ptr() as u64,
        log_level: 0,
        log_size: 0,
        log_buf: 0,
        kern_version: 0,
        prog_flags: 0,
        prog_name: name,
        prog_ifindex: 0,
        expected_attach_type: 0,
    };
    // SAFETY: the attribute points to live instructions and a NUL-terminated license for
    // the duration of the call; its size is given.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_PROG_LOAD,
            &load as *const ProgLoad,
            std::mem::size_of::<ProgLoad>(),
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a new descriptor the kernel just gave us.
    let prog = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    let attach = ProgAttach {
        target_fd: group.as_raw_fd() as u32,
        attach_bpf_fd: prog.as_raw_fd() as u32,
        attach_type: BPF_CGROUP_DEVICE,
        attach_flags: BPF_F_ALLOW_MULTI,
        replace_bpf_fd: 0,
    };
    // SAFETY: as above; the descriptors are open.
    let r = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_PROG_ATTACH,
            &attach as *const ProgAttach,
            std::mem::size_of::<ProgAttach>(),
        )
    };
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // The attachment keeps the program; our descriptor goes.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_for_an_oci_runtime() {
        assert_eq!(
            Rule::device(false, 10, 200, "rw").oci(),
            serde_json::json!({"allow": true, "type": "c", "major": 10, "minor": 200, "access": "rw"})
        );
        assert_eq!(
            Rule(CHAR, Some(136), None, ALL).oci(),
            serde_json::json!({"allow": true, "type": "c", "major": 136, "access": "rwm"})
        );
    }

    #[test]
    fn the_program_name_fits_with_its_nul() {
        let name = prog_name();
        assert!(name.starts_with(b"podbag_devices\0"), "{name:?}");
        assert_eq!(name[15], 0);
    }

    /// Run the program on one access, as the kernel would (a small interpreter of the
    /// instructions it uses).
    fn allows(kind: i32, major: i32, minor: i32, access: i32) -> bool {
        allows_with(&[], kind, major, minor, access)
    }

    fn allows_with(extra: &[Rule], kind: i32, major: i32, minor: i32, access: i32) -> bool {
        let p = program(extra);
        let mut r = [0i64; 11];
        let ctx = [((access << 16) | kind) as i64, major as i64, minor as i64];
        let mut pc = 0usize;
        loop {
            let i = p[pc];
            let (dst, src) = ((i.regs & 0x0f) as usize, (i.regs >> 4) as usize);
            pc += 1;
            match i.code {
                LDX_W => r[dst] = ctx[(i.off / 4) as usize],
                AND32_K => r[dst] &= i.imm as i64,
                RSH32_K => r[dst] >>= i.imm,
                MOV32_X => r[dst] = r[src],
                MOV32_K => r[dst] = i.imm as i64,
                JNE_K if r[dst] != i.imm as i64 => pc += i.off as usize,
                JNE_X if r[dst] != r[src] => pc += i.off as usize,
                JNE_K | JNE_X => {}
                EXIT => return r[0] == 1,
                other => panic!("unexpected instruction {other:#x}"),
            }
        }
    }

    #[test]
    fn the_usual_devices_open_and_others_do_not() {
        for (major, minor) in [
            (1, 3),
            (1, 5),
            (1, 7),
            (1, 8),
            (1, 9),
            (5, 0),
            (5, 2),
            (136, 7),
            (10, 200),
        ] {
            assert!(allows(CHAR, major, minor, READ | WRITE), "{major}:{minor}");
        }
        // The host's disk, a block device: made, never opened.
        assert!(allows(BLOCK, 253, 0, MKNOD));
        assert!(!allows(BLOCK, 253, 0, READ));
        assert!(!allows(BLOCK, 8, 0, READ | WRITE));
        // Other character devices: /dev/mem, /dev/kmsg, /dev/fuse.
        assert!(!allows(CHAR, 1, 1, READ));
        assert!(!allows(CHAR, 1, 11, WRITE));
        assert!(!allows(CHAR, 10, 229, READ | WRITE));
        assert!(allows(CHAR, 1, 1, MKNOD));
        // Asking for more than a rule allows is refused.
        assert!(!allows(BLOCK, 253, 0, MKNOD | READ));
    }

    #[test]
    fn given_devices_open_as_their_rule_says() {
        let fuse = Rule::device(false, 10, 229, "rw");
        let disk = Rule::device(true, 8, 0, "r");
        let extra = [fuse, disk];
        assert!(allows_with(&extra, CHAR, 10, 229, READ | WRITE));
        assert!(allows_with(&extra, BLOCK, 8, 0, READ));
        assert!(!allows_with(&extra, BLOCK, 8, 0, WRITE));
        assert!(!allows_with(&extra, BLOCK, 8, 1, READ));
        assert!(
            allows_with(&extra, CHAR, 1, 3, READ),
            "the usual ones still open"
        );
        assert_eq!(
            Rule::device(false, 1, 2, "mrw"),
            Rule(CHAR, Some(1), Some(2), ALL)
        );
    }

    #[test]
    fn written_rules_open_devices_by_type_and_number() {
        let rule = |text: &str| Rule::from(&text.parse::<crate::spec::DeviceRule>().unwrap());
        // Every USB device, as a character device.
        let usb = [rule("c 189:* rw")];
        assert!(allows_with(&usb, CHAR, 189, 0, READ | WRITE));
        assert!(allows_with(&usb, CHAR, 189, 131, READ));
        assert!(!allows_with(&usb, BLOCK, 189, 0, READ), "another type");
        assert!(!allows_with(&usb, CHAR, 188, 0, READ), "another major");
        // One minor of any major, read only.
        let minor = [rule("b *:7 r")];
        assert!(allows_with(&minor, BLOCK, 8, 7, READ));
        assert!(!allows_with(&minor, BLOCK, 8, 7, WRITE));
        assert!(!allows_with(&minor, BLOCK, 8, 6, READ));
        // `a` is both types.
        let both = [rule("a 42:* rwm")];
        assert!(allows_with(&both, CHAR, 42, 1, ALL));
        assert!(allows_with(&both, BLOCK, 42, 9, READ));
        assert!(!allows_with(&both, BLOCK, 43, 9, READ));
        assert!(
            !allows_with(&both, BLOCK, 253, 0, READ),
            "the host's disk stays closed"
        );
        assert_eq!(
            rule("a *:* rwm").oci(),
            serde_json::json!({"allow": true, "type": "a", "access": "rwm"})
        );
    }
}

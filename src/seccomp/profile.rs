//! seccomp profiles in the OCI or the Docker JSON format: parsed when a container is
//! created, compiled to classic BPF for the native CPU type in the container process.

use super::{
    Arch, ENOSYS, EPERM, Insn, MAX_INSNS, OFFSET_ARCH, OFFSET_NR, Program, RET_ALLOW, RET_ERRNO,
    RET_KILL_PROCESS, RET_KILL_THREAD, RET_LOG, RET_TRACE, RET_TRAP, X32_SYSCALL_BIT, and,
    audit_arch, ja, jeq, jge, jgt, load, ret, syscall_number,
};
use crate::error::{Error, ErrorKind, Result};
use serde::{Deserialize, Deserializer, Serialize};

/// A seccomp profile. Unknown fields (such as Docker's `comment`) are ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub default_action: Action,
    #[serde(default)]
    pub default_errno_ret: Option<u32>,
    #[serde(default, deserialize_with = "or_default")]
    pub architectures: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub arch_map: Vec<ArchMap>,
    #[serde(default, deserialize_with = "or_default")]
    pub flags: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub syscalls: Vec<Rule>,
    #[serde(default, deserialize_with = "or_default")]
    pub listener_path: String,
    #[serde(default, deserialize_with = "or_default")]
    pub listener_metadata: String,
}

/// Docker's map from a CPU type to the CPU types its calls may come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchMap {
    #[serde(default, deserialize_with = "or_default")]
    pub architecture: String,
    #[serde(default, deserialize_with = "or_default")]
    pub sub_architectures: Vec<String>,
}

/// One rule: what happens to the calls `names` (or Docker's old single `name`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    #[serde(default, deserialize_with = "or_default")]
    pub names: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub name: String,
    pub action: Action,
    #[serde(default)]
    pub errno_ret: Option<u32>,
    #[serde(default, deserialize_with = "or_default")]
    pub args: Vec<Arg>,
    #[serde(default, deserialize_with = "or_default")]
    pub includes: Filter,
    #[serde(default, deserialize_with = "or_default")]
    pub excludes: Filter,
}

/// Docker's conditions on a rule: capabilities, CPU types, kernel version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    #[serde(default, deserialize_with = "or_default")]
    pub caps: Vec<String>,
    #[serde(default, deserialize_with = "or_default")]
    pub arches: Vec<String>,
    #[serde(default)]
    pub min_kernel: Option<String>,
}

/// A condition on one argument of the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Arg {
    pub index: u32,
    #[serde(default)]
    pub value: u64,
    #[serde(default)]
    pub value_two: u64,
    pub op: Op,
}

/// How an argument is compared (`SCMP_CMP_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    #[serde(rename = "SCMP_CMP_NE")]
    Ne,
    #[serde(rename = "SCMP_CMP_LT")]
    Lt,
    #[serde(rename = "SCMP_CMP_LE")]
    Le,
    #[serde(rename = "SCMP_CMP_EQ")]
    Eq,
    #[serde(rename = "SCMP_CMP_GE")]
    Ge,
    #[serde(rename = "SCMP_CMP_GT")]
    Gt,
    #[serde(rename = "SCMP_CMP_MASKED_EQ")]
    MaskedEq,
}

/// What the filter does with a call (`SCMP_ACT_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    #[serde(rename = "SCMP_ACT_ALLOW")]
    Allow,
    #[serde(rename = "SCMP_ACT_ERRNO")]
    Errno,
    #[serde(rename = "SCMP_ACT_KILL_THREAD", alias = "SCMP_ACT_KILL")]
    KillThread,
    #[serde(rename = "SCMP_ACT_KILL_PROCESS")]
    KillProcess,
    #[serde(rename = "SCMP_ACT_TRAP")]
    Trap,
    #[serde(rename = "SCMP_ACT_TRACE")]
    Trace,
    #[serde(rename = "SCMP_ACT_LOG")]
    Log,
    #[serde(rename = "SCMP_ACT_NOTIFY")]
    Notify,
}

/// `null` reads as the default value, as Go's JSON decoder does.
fn or_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// The flags podbag passes to `seccomp(2)`.
pub(super) const FLAGS: [(&str, u32); 3] = [
    ("SECCOMP_FILTER_FLAG_TSYNC", super::FLAG_TSYNC),
    ("SECCOMP_FILTER_FLAG_LOG", super::FLAG_LOG),
    ("SECCOMP_FILTER_FLAG_SPEC_ALLOW", super::FLAG_SPEC_ALLOW),
];

/// Read a profile and check it can be used.
pub fn parse(text: &str) -> Result<Profile> {
    let profile: Profile = serde_json::from_str(text).map_err(|e| {
        Error::new(
            ErrorKind::InvalidInput,
            "invalid seccomp profile",
            e.to_string(),
            "check the profile against the OCI seccomp format",
        )
    })?;
    let unsupported = |why: String| {
        Error::new(
            ErrorKind::Unsupported,
            "cannot use the seccomp profile",
            why,
            "remove it from the profile; podbag has no seccomp agent",
        )
    };
    let invalid = |why: String| {
        Error::new(
            ErrorKind::InvalidInput,
            "invalid seccomp profile",
            why,
            "check the profile against the OCI seccomp format",
        )
    };
    if profile.default_action == Action::Notify {
        return Err(unsupported(
            "defaultAction is SCMP_ACT_NOTIFY, which needs a seccomp agent".into(),
        ));
    }
    if !profile.listener_path.is_empty() {
        return Err(unsupported("listenerPath names a seccomp agent".into()));
    }
    if !profile.listener_metadata.is_empty() {
        return Err(unsupported(
            "listenerMetadata is for a seccomp agent".into(),
        ));
    }
    for flag in &profile.flags {
        if !FLAGS.iter().any(|(name, _)| name == flag) {
            return Err(unsupported(format!(
                "flags has {flag}, which podbag does not support"
            )));
        }
    }
    // The kernel takes errno values up to 4095 (MAX_ERRNO); a larger one would be cut to
    // 16 bits, and 0 means "succeed without the call".
    let too_big = |field: String, errno: Option<u32>| match errno {
        Some(e) if e > MAX_ERRNO => Err(invalid(format!(
            "{field} is {e}; errno values go up to {MAX_ERRNO}"
        ))),
        _ => Ok(()),
    };
    too_big("defaultErrnoRet".into(), profile.default_errno_ret)?;
    for (i, rule) in profile.syscalls.iter().enumerate() {
        too_big(format!("syscalls[{i}].errnoRet"), rule.errno_ret)?;
        if rule.action == Action::Notify {
            return Err(unsupported(format!(
                "syscalls[{i}].action is SCMP_ACT_NOTIFY, which needs a seccomp agent"
            )));
        }
        if rule.names.is_empty() && rule.name.is_empty() {
            return Err(invalid(format!("syscalls[{i}] has neither names nor name")));
        }
        if let Some(arg) = rule.args.iter().find(|a| a.index > 5) {
            return Err(invalid(format!(
                "syscalls[{i}].args has index {}; system calls have arguments 0 to 5",
                arg.index
            )));
        }
    }
    Ok(profile)
}

/// The highest errno value the kernel returns (`MAX_ERRNO`).
const MAX_ERRNO: u32 = 4095;

/// Marks a jump to the end of the rule being built; replaced once its length is known.
/// Real offsets inside a rule stay far below it.
const FAIL: u8 = u8::MAX;

/// Where the arguments start in `struct seccomp_data`: 8 bytes each, low half first.
const OFFSET_ARGS: u32 = 16;

/// The rules of one system call, in the order they are checked.
struct Call {
    nr: u32,
    /// Argument conditions (all must hold) and the return value when they do.
    conditional: Vec<(Vec<Arg>, u32)>,
    /// The return value when no conditional rule matched.
    unconditional: Option<u32>,
}

/// Compile `p` for `arch`, for a container that keeps the capabilities `caps` on a kernel
/// of version `kernel`. Calls of other CPU types get ENOSYS, as with the default filter.
pub fn compile(p: &Profile, arch: Arch, caps: u64, kernel: (u32, u32)) -> Result<Program> {
    let (scmp, docker) = super::arch_names(arch);
    if !p.architectures.is_empty() || !p.arch_map.is_empty() {
        let listed = p.architectures.iter().any(|a| a == scmp)
            || p.arch_map
                .iter()
                .any(|m| m.architecture == scmp || m.sub_architectures.iter().any(|a| a == scmp));
        if !listed {
            return Err(invalid(format!("the profile has no rules for {scmp}")));
        }
    }
    let default = return_value(p.default_action, p.default_errno_ret)?;
    let mut calls: Vec<Call> = Vec::new();
    // The highest call the profile names: newer calls get ENOSYS in a deny-by-default
    // profile, so that the C library falls back to older calls (runc does the same).
    let mut highest: Option<u32> = None;
    for rule in &p.syscalls {
        if !applies(rule, docker, caps, kernel)? {
            continue;
        }
        let value = return_value(rule.action, rule.errno_ret)?;
        let single = (!rule.name.is_empty()).then_some(&rule.name);
        for name in rule.names.iter().chain(single) {
            let Some(nr) = syscall_number(arch, name) else {
                continue; // not a call of this CPU type, as with runc
            };
            highest = highest.max(Some(nr));
            if value == default {
                continue;
            }
            let call = match calls.iter().position(|c| c.nr == nr) {
                Some(i) => &mut calls[i],
                None => {
                    calls.push(Call {
                        nr,
                        conditional: Vec::new(),
                        unconditional: None,
                    });
                    calls.last_mut().expect("just pushed")
                }
            };
            if rule.args.is_empty() {
                if call.unconditional.is_some_and(|v| v != value) {
                    return Err(invalid(format!(
                        "the profile gives {name} two different actions"
                    )));
                }
                call.unconditional = Some(value);
            } else if repeats_an_index(&rule.args) {
                // runc makes one rule per argument when an index comes twice.
                for arg in &rule.args {
                    call.conditional.push((vec![arg.clone()], value));
                }
            } else {
                call.conditional.push((rule.args.clone(), value));
            }
        }
    }

    let mut insns = vec![
        load(OFFSET_ARCH),
        jeq(audit_arch(arch), 1, 0),
        ret(RET_ERRNO | ENOSYS),
        load(OFFSET_NR),
    ];
    if arch == Arch::X86_64 {
        insns.extend([jge(X32_SYSCALL_BIT, 0, 1), ret(RET_ERRNO | ENOSYS)]);
    }
    if let Some(highest) =
        highest.filter(|_| !matches!(p.default_action, Action::Allow | Action::Log))
    {
        insns.extend([jgt(highest, 0, 1), ret(RET_ERRNO | ENOSYS)]);
    }
    // Each call's block ends in a return, so the accumulator holds the call number at
    // the start of every block.
    for call in &calls {
        let body = call_body(call, default);
        match u8::try_from(body.len()) {
            Ok(len) => insns.push(jeq(call.nr, 0, len)),
            Err(_) => insns.extend([jeq(call.nr, 1, 0), ja(body.len() as u32)]),
        }
        insns.extend(body);
    }
    insns.push(ret(default));
    if insns.len() > MAX_INSNS {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot use the seccomp profile",
            format!(
                "the profile compiles to more than {MAX_INSNS} instructions ({})",
                insns.len()
            ),
            "make the profile shorter: merge rules with the same action",
        ));
    }
    let flags = p
        .flags
        .iter()
        .filter_map(|f| FLAGS.iter().find(|(name, _)| name == f))
        .fold(0, |all, (_, bit)| all | bit);
    Ok(Program { insns, flags })
}

/// `p` as an OCI runtime's `linux.seccomp` for `arch`, for a container that keeps the
/// capabilities `caps` on a kernel of version `kernel`, as Docker turns its profiles into
/// OCI ones: Docker's `includes` and `excludes` are decided here, `name` joins `names`, and
/// the CPU types come from `architectures` or from the `archMap` entries of `arch`. The
/// runtime compiles it. `parse` and `compile` have checked it.
pub fn to_oci(p: &Profile, arch: Arch, caps: u64, kernel: (u32, u32)) -> Result<serde_json::Value> {
    use serde_json::json;
    let (scmp, docker) = super::arch_names(arch);
    let mut arches = p.architectures.clone();
    for m in &p.arch_map {
        if m.architecture == scmp || m.sub_architectures.iter().any(|a| a == scmp) {
            arches.push(m.architecture.clone());
            arches.extend(m.sub_architectures.iter().cloned());
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    arches.retain(|a| seen.insert(a.clone()));
    let mut syscalls = Vec::new();
    for rule in &p.syscalls {
        if !applies(rule, docker, caps, kernel)? {
            continue;
        }
        let single = (!rule.name.is_empty()).then_some(&rule.name);
        let names: Vec<&String> = rule.names.iter().chain(single).collect();
        let mut out = json!({"names": names, "action": rule.action});
        if let Some(errno) = rule.errno_ret {
            out["errnoRet"] = json!(errno);
        }
        if !rule.args.is_empty() {
            out["args"] = json!(rule.args);
        }
        syscalls.push(out);
    }
    let mut out = json!({"defaultAction": p.default_action, "syscalls": syscalls});
    if let Some(errno) = p.default_errno_ret {
        out["defaultErrnoRet"] = json!(errno);
    }
    if !arches.is_empty() {
        out["architectures"] = json!(arches);
    }
    if !p.flags.is_empty() {
        out["flags"] = json!(p.flags);
    }
    Ok(out)
}

fn invalid(why: String) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "invalid seccomp profile",
        why,
        "check the profile against the OCI seccomp format",
    )
}

/// The filter's return value for `action`; errno EPERM unless given.
fn return_value(action: Action, errno: Option<u32>) -> Result<u32> {
    let errno = errno.unwrap_or(EPERM);
    Ok(match action {
        Action::Allow => RET_ALLOW,
        Action::Errno => RET_ERRNO | errno,
        Action::KillThread => RET_KILL_THREAD,
        Action::KillProcess => RET_KILL_PROCESS,
        Action::Trap => RET_TRAP,
        Action::Trace => RET_TRACE | errno,
        Action::Log => RET_LOG,
        Action::Notify => {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "cannot use the seccomp profile",
                "SCMP_ACT_NOTIFY needs a seccomp agent",
                "remove it from the profile; podbag has no seccomp agent",
            ));
        }
    })
}

/// Whether Docker's `includes` hold and its `excludes` do not.
fn applies(rule: &Rule, docker_arch: &str, caps: u64, kernel: (u32, u32)) -> Result<bool> {
    // A capability podbag does not know is not granted, as in Docker.
    let granted = |name: &String| crate::caps::number(name).is_ok_and(|n| caps & (1u64 << n) != 0);
    let at_least = |min: &Option<String>| -> Result<Option<bool>> {
        match min.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
            None => Ok(None),
            Some(m) => crate::envcheck::parse_kernel(m)
                .map(|v| Some(kernel >= v))
                .ok_or_else(|| invalid(format!("minKernel {m:?} is not a kernel version"))),
        }
    };
    let (inc, exc) = (&rule.includes, &rule.excludes);
    Ok(inc.caps.iter().all(granted)
        && (inc.arches.is_empty() || inc.arches.iter().any(|a| a == docker_arch))
        && at_least(&inc.min_kernel)? != Some(false)
        && !exc.caps.iter().any(granted)
        && !exc.arches.iter().any(|a| a == docker_arch)
        && at_least(&exc.min_kernel)? != Some(true))
}

fn repeats_an_index(args: &[Arg]) -> bool {
    args.iter()
        .enumerate()
        .any(|(i, a)| args[..i].iter().any(|b| b.index == a.index))
}

/// The block of one call: its unconditional rule's return value, else its conditional
/// rules in order, then the default.
fn call_body(call: &Call, default: u32) -> Vec<Insn> {
    // As libseccomp: a call's unconditional rule wins, and its conditional rules are left
    // out (runc and crun deny with it whatever the arguments).
    if let Some(value) = call.unconditional {
        return vec![ret(value)];
    }
    let mut body = Vec::new();
    for (args, value) in &call.conditional {
        let mut rule: Vec<Insn> = args.iter().flat_map(arg_check).collect();
        rule.push(ret(*value));
        let len = rule.len();
        for (i, insn) in rule.iter_mut().enumerate() {
            let to_end = u8::try_from(len - i - 1).expect("a rule is short");
            if insn.jt == FAIL {
                insn.jt = to_end;
            }
            if insn.jf == FAIL {
                insn.jf = to_end;
            }
        }
        body.extend(rule);
    }
    body.push(ret(default));
    body
}

/// Check one argument as a 64-bit unsigned value: the high half decides unless it is
/// equal, then the low half. Falls through when the condition holds, jumps to `FAIL`
/// when not.
fn arg_check(arg: &Arg) -> Vec<Insn> {
    let low = OFFSET_ARGS + 8 * arg.index;
    let high = low + 4;
    let (vh, vl) = ((arg.value >> 32) as u32, arg.value as u32);
    let (wh, wl) = ((arg.value_two >> 32) as u32, arg.value_two as u32);
    match arg.op {
        Op::Eq => vec![load(high), jeq(vh, 0, FAIL), load(low), jeq(vl, 0, FAIL)],
        Op::Ne => vec![load(high), jeq(vh, 0, 2), load(low), jeq(vl, FAIL, 0)],
        Op::Gt => vec![
            load(high),
            jgt(vh, 3, 0),
            jeq(vh, 0, FAIL),
            load(low),
            jgt(vl, 0, FAIL),
        ],
        Op::Ge => vec![
            load(high),
            jgt(vh, 3, 0),
            jeq(vh, 0, FAIL),
            load(low),
            jge(vl, 0, FAIL),
        ],
        Op::Lt => vec![
            load(high),
            jgt(vh, FAIL, 0),
            jeq(vh, 0, 2),
            load(low),
            jge(vl, FAIL, 0),
        ],
        Op::Le => vec![
            load(high),
            jgt(vh, FAIL, 0),
            jeq(vh, 0, 2),
            load(low),
            jgt(vl, FAIL, 0),
        ],
        Op::MaskedEq => vec![
            load(high),
            and(vh),
            jeq(wh, 0, FAIL),
            load(low),
            and(vl),
            jeq(wl, 0, FAIL),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;
    use crate::seccomp::{
        Arch, Insn, RET_ALLOW, RET_ERRNO, RET_KILL_PROCESS, RET_KILL_THREAD, RET_LOG, RET_TRACE,
        RET_TRAP, eval_args,
    };

    const AUDIT_X86_64: u32 = 0xc000_003e;
    const AUDIT_AARCH64: u32 = 0xc000_00b7;

    fn p(json: &str) -> Profile {
        parse(json).unwrap()
    }

    /// The program of `json` on aarch64, with Docker's default capabilities, on Linux 6.8.
    fn arm(json: &str) -> Vec<Insn> {
        compile(&p(json), Arch::Aarch64, crate::caps::DEFAULT, (6, 8))
            .unwrap()
            .insns
    }

    /// The result of the aarch64 call `nr` with `args`.
    fn call(prog: &[Insn], nr: u32, args: [u64; 6]) -> u32 {
        eval_args(prog, nr, AUDIT_AARCH64, args)
    }

    const NO_ARGS: [u64; 6] = [0; 6];

    #[test]
    fn an_oci_runtime_gets_the_rules_that_apply() {
        let docker = p(r#"{
            "defaultAction": "SCMP_ACT_ERRNO",
            "defaultErrnoRet": 1,
            "archMap": [
                {"architecture": "SCMP_ARCH_X86_64", "subArchitectures": ["SCMP_ARCH_X86"]},
                {"architecture": "SCMP_ARCH_AARCH64", "subArchitectures": ["SCMP_ARCH_ARM"]}
            ],
            "flags": ["SECCOMP_FILTER_FLAG_LOG"],
            "syscalls": [
                {"names": ["read", "write"], "action": "SCMP_ACT_ALLOW"},
                {"name": "mkdirat", "action": "SCMP_ACT_ERRNO", "errnoRet": 13},
                {"names": ["bpf"], "action": "SCMP_ACT_ALLOW",
                 "includes": {"caps": ["CAP_SYS_ADMIN"]}},
                {"names": ["personality"], "action": "SCMP_ACT_ALLOW",
                 "args": [{"index": 0, "value": 8, "op": "SCMP_CMP_EQ"}],
                 "excludes": {"arches": ["amd64"]}}
            ]
        }"#);
        let oci = to_oci(&docker, Arch::Aarch64, crate::caps::DEFAULT, (6, 8)).unwrap();
        assert_eq!(
            oci,
            serde_json::json!({
                "defaultAction": "SCMP_ACT_ERRNO",
                "defaultErrnoRet": 1,
                "architectures": ["SCMP_ARCH_AARCH64", "SCMP_ARCH_ARM"],
                "flags": ["SECCOMP_FILTER_FLAG_LOG"],
                "syscalls": [
                    {"names": ["read", "write"], "action": "SCMP_ACT_ALLOW"},
                    {"names": ["mkdirat"], "action": "SCMP_ACT_ERRNO", "errnoRet": 13},
                    {"names": ["personality"], "action": "SCMP_ACT_ALLOW",
                     "args": [{"index": 0, "value": 8, "valueTwo": 0, "op": "SCMP_CMP_EQ"}]}
                ]
            })
        );
        // With CAP_SYS_ADMIN, bpf is allowed; on x86_64, personality's rule is left out.
        let admin = crate::caps::DEFAULT | 1 << crate::caps::number("CAP_SYS_ADMIN").unwrap();
        let x86 = to_oci(&docker, Arch::X86_64, admin, (6, 8)).unwrap();
        let names: Vec<&serde_json::Value> = x86["syscalls"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["names"][0])
            .collect();
        assert_eq!(names, ["read", "mkdirat", "bpf"]);
        assert_eq!(
            x86["architectures"],
            serde_json::json!(["SCMP_ARCH_X86_64", "SCMP_ARCH_X86"])
        );
    }

    #[test]
    fn parses_oci_and_docker_profiles() {
        let oci = parse(
            r#"{
                "defaultAction": "SCMP_ACT_ERRNO",
                "defaultErrnoRet": 38,
                "architectures": ["SCMP_ARCH_AARCH64"],
                "flags": ["SECCOMP_FILTER_FLAG_LOG"],
                "syscalls": [{
                    "names": ["read", "write"],
                    "action": "SCMP_ACT_ALLOW",
                    "errnoRet": 5,
                    "args": [{"index": 1, "value": 2, "valueTwo": 0, "op": "SCMP_CMP_EQ"}]
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            oci,
            Profile {
                default_action: Action::Errno,
                default_errno_ret: Some(38),
                architectures: vec!["SCMP_ARCH_AARCH64".into()],
                arch_map: vec![],
                flags: vec!["SECCOMP_FILTER_FLAG_LOG".into()],
                syscalls: vec![Rule {
                    names: vec!["read".into(), "write".into()],
                    name: String::new(),
                    action: Action::Allow,
                    errno_ret: Some(5),
                    args: vec![Arg {
                        index: 1,
                        value: 2,
                        value_two: 0,
                        op: Op::Eq,
                    }],
                    includes: Filter::default(),
                    excludes: Filter::default(),
                }],
                listener_path: String::new(),
                listener_metadata: String::new(),
            }
        );

        let docker = parse(
            r#"{
                "defaultAction": "SCMP_ACT_ERRNO",
                "archMap": [{
                    "architecture": "SCMP_ARCH_X86_64",
                    "subArchitectures": ["SCMP_ARCH_X86", "SCMP_ARCH_X32"]
                }],
                "syscalls": [{
                    "name": "bpf",
                    "comment": "only with CAP_SYS_ADMIN on arm64",
                    "action": "SCMP_ACT_KILL",
                    "args": null,
                    "includes": {"caps": ["CAP_SYS_ADMIN"], "arches": ["arm64"], "minKernel": "4.8"},
                    "excludes": {"caps": ["CAP_SYS_ADMIN"]}
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(
            docker.arch_map,
            vec![ArchMap {
                architecture: "SCMP_ARCH_X86_64".into(),
                sub_architectures: vec!["SCMP_ARCH_X86".into(), "SCMP_ARCH_X32".into()],
            }]
        );
        assert_eq!(
            docker.syscalls,
            vec![Rule {
                names: vec![],
                name: "bpf".into(),
                action: Action::KillThread,
                errno_ret: None,
                args: vec![],
                includes: Filter {
                    caps: vec!["CAP_SYS_ADMIN".into()],
                    arches: vec!["arm64".into()],
                    min_kernel: Some("4.8".into()),
                },
                excludes: Filter {
                    caps: vec!["CAP_SYS_ADMIN".into()],
                    arches: vec![],
                    min_kernel: None,
                },
            }]
        );
    }

    #[test]
    fn refuses_notify_listener_and_unknown_flags() {
        for (json, field) in [
            (r#"{"defaultAction":"SCMP_ACT_NOTIFY"}"#, "defaultAction"),
            (
                r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_NOTIFY"}]}"#,
                "syscalls",
            ),
            (
                r#"{"defaultAction":"SCMP_ACT_ALLOW","listenerPath":"/run/agent.sock"}"#,
                "listenerPath",
            ),
            (
                r#"{"defaultAction":"SCMP_ACT_ALLOW","flags":["SECCOMP_FILTER_FLAG_NEW_LISTENER"]}"#,
                "flags",
            ),
            (
                r#"{"defaultAction":"SCMP_ACT_ALLOW","flags":["SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV"]}"#,
                "flags",
            ),
        ] {
            let e = parse(json).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Unsupported, "{json}");
            assert!(e.why.contains(field), "{json}: {}", e.why);
        }
    }

    #[test]
    fn refuses_malformed_profiles() {
        for json in [
            "not json",
            r#"{"defaultAction":"SCMP_ACT_FOO"}"#,
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO","args":[{"index":6,"value":0,"op":"SCMP_CMP_EQ"}]}]}"#,
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"action":"SCMP_ACT_ERRNO"}]}"#,
            "{}",
        ] {
            assert_eq!(
                parse(json).unwrap_err().kind,
                ErrorKind::InvalidInput,
                "{json}"
            );
        }
    }

    #[test]
    fn allow_list_profile_allows_only_listed_calls() {
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{"names":["read","write","execve"],"action":"SCMP_ACT_ALLOW"}]}"#,
        );
        for nr in [63, 64, 221] {
            assert_eq!(call(&prog, nr, NO_ARGS), RET_ALLOW, "{nr}");
        }
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ERRNO | 1);
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ERRNO","defaultErrnoRet":38,"syscalls":[{"names":["read","write","execve"],"action":"SCMP_ACT_ALLOW"}]}"#,
        );
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ERRNO | 38);
    }

    #[test]
    fn deny_list_profile_denies_listed_calls_with_their_errno() {
        let prog = arm(r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[
                {"names":["mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":13},
                {"names":["unlinkat"],"action":"SCMP_ACT_ERRNO"}]}"#);
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ERRNO | 13);
        assert_eq!(call(&prog, 35, NO_ARGS), RET_ERRNO | 1);
        assert_eq!(call(&prog, 63, NO_ARGS), RET_ALLOW);
    }

    #[test]
    fn actions_map_to_kernel_values() {
        let prog = arm(r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[
                {"names":["read"],"action":"SCMP_ACT_KILL"},
                {"names":["write"],"action":"SCMP_ACT_KILL_THREAD"},
                {"names":["openat"],"action":"SCMP_ACT_KILL_PROCESS"},
                {"names":["close"],"action":"SCMP_ACT_TRAP"},
                {"names":["getpid"],"action":"SCMP_ACT_LOG"},
                {"names":["getppid"],"action":"SCMP_ACT_TRACE","errnoRet":5}]}"#);
        assert_eq!(call(&prog, 63, NO_ARGS), RET_KILL_THREAD);
        assert_eq!(call(&prog, 64, NO_ARGS), RET_KILL_THREAD);
        assert_eq!(call(&prog, 56, NO_ARGS), RET_KILL_PROCESS);
        assert_eq!(RET_KILL_PROCESS, 0x8000_0000);
        assert_eq!(call(&prog, 57, NO_ARGS), RET_TRAP);
        assert_eq!(RET_TRAP, 0x0003_0000);
        assert_eq!(call(&prog, 172, NO_ARGS), RET_LOG);
        assert_eq!(RET_LOG, 0x7ffc_0000);
        assert_eq!(call(&prog, 173, NO_ARGS), RET_TRACE | 5);
        assert_eq!(RET_TRACE | 5, 0x7ff0_0005);
    }

    #[test]
    fn argument_conditions_compare_64_bit_values() {
        let v: u64 = 0x1_0000_0002;
        type Holds = fn(u64, u64) -> bool;
        let ops: [(&str, Holds); 6] = [
            ("SCMP_CMP_EQ", |a, v| a == v),
            ("SCMP_CMP_NE", |a, v| a != v),
            ("SCMP_CMP_GT", |a, v| a > v),
            ("SCMP_CMP_GE", |a, v| a >= v),
            ("SCMP_CMP_LT", |a, v| a < v),
            ("SCMP_CMP_LE", |a, v| a <= v),
        ];
        for (op, holds) in ops {
            let prog = arm(&format!(
                r#"{{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{{"names":["read"],"action":"SCMP_ACT_ERRNO",
                    "args":[{{"index":1,"value":{v},"op":"{op}"}}]}}]}}"#
            ));
            for a in [0x1_0000_0002, 0x2, 0x1_0000_0001, 0x2_0000_0000] {
                let expected = if holds(a, v) {
                    RET_ERRNO | 1
                } else {
                    RET_ALLOW
                };
                assert_eq!(call(&prog, 63, [0, a, 0, 0, 0, 0]), expected, "{op} {a:#x}");
            }
        }
        let prog = arm(&format!(
            r#"{{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{{"names":["read"],"action":"SCMP_ACT_ERRNO",
                "args":[{{"index":5,"value":{},"valueTwo":{},"op":"SCMP_CMP_MASKED_EQ"}}]}}]}}"#,
            0xff00_0000_00ffu64, 0x0100_0000_0001u64
        ));
        assert_eq!(
            call(&prog, 63, [0, 0, 0, 0, 0, 0x01ab_0000_0001]),
            RET_ERRNO | 1
        );
        assert_eq!(
            call(&prog, 63, [0, 0, 0, 0, 0, 0x0100_0000_0002]),
            RET_ALLOW
        );
    }

    #[test]
    fn several_args_in_a_rule_must_all_match() {
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO",
                "args":[{"index":0,"value":1,"op":"SCMP_CMP_EQ"},{"index":2,"value":3,"op":"SCMP_CMP_EQ"}]}]}"#,
        );
        assert_eq!(call(&prog, 63, [1, 9, 3, 0, 0, 0]), RET_ERRNO | 1);
        assert_eq!(call(&prog, 63, [1, 9, 4, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(&prog, 63, [2, 9, 3, 0, 0, 0]), RET_ALLOW);
    }

    #[test]
    fn the_same_argument_twice_makes_separate_rules() {
        // Like Docker's personality rule: each value allowed on its own.
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{"names":["personality"],"action":"SCMP_ACT_ALLOW",
                "args":[{"index":0,"value":0,"op":"SCMP_CMP_EQ"},{"index":0,"value":8,"op":"SCMP_CMP_EQ"}]}]}"#,
        );
        assert_eq!(call(&prog, 92, [0; 6]), RET_ALLOW);
        assert_eq!(call(&prog, 92, [8, 0, 0, 0, 0, 0]), RET_ALLOW);
        assert_eq!(call(&prog, 92, [4, 0, 0, 0, 0, 0]), RET_ERRNO | 1);
    }

    #[test]
    fn includes_and_excludes_follow_caps_arches_and_kernel() {
        let rule = |cond: &str| {
            p(&format!(
                r#"{{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{{"names":["mkdirat"],"action":"SCMP_ACT_ALLOW",{cond}}}]}}"#
            ))
        };
        let run = |profile: &Profile, caps: u64, kernel: (u32, u32)| {
            let prog = compile(profile, Arch::Aarch64, caps, kernel).unwrap().insns;
            call(&prog, 34, NO_ARGS)
        };
        let def = crate::caps::DEFAULT;
        let admin = def | 1 << crate::caps::number("SYS_ADMIN").unwrap();
        let with_admin = rule(r#""includes":{"caps":["CAP_SYS_ADMIN"]}"#);
        assert_eq!(run(&with_admin, def, (6, 8)), RET_ERRNO | 1);
        assert_eq!(run(&with_admin, admin, (6, 8)), RET_ALLOW);
        let without_admin = rule(r#""excludes":{"caps":["CAP_SYS_ADMIN"]}"#);
        assert_eq!(run(&without_admin, def, (6, 8)), RET_ALLOW);
        assert_eq!(run(&without_admin, admin, (6, 8)), RET_ERRNO | 1);
        let amd64 = rule(r#""includes":{"arches":["amd64"]}"#);
        assert_eq!(run(&amd64, def, (6, 8)), RET_ERRNO | 1);
        let arm64 = rule(r#""includes":{"arches":["arm64"]}"#);
        assert_eq!(run(&arm64, def, (6, 8)), RET_ALLOW);
        let not_arm64 = rule(r#""excludes":{"arches":["arm64"]}"#);
        assert_eq!(run(&not_arm64, def, (6, 8)), RET_ERRNO | 1);
        let new_kernel = rule(r#""includes":{"minKernel":"6.1"}"#);
        assert_eq!(run(&new_kernel, def, (5, 15)), RET_ERRNO | 1);
        assert_eq!(run(&new_kernel, def, (6, 8)), RET_ALLOW);
        assert_eq!(run(&new_kernel, def, (6, 1)), RET_ALLOW);
    }

    #[test]
    fn foreign_arch_and_x32_get_enosys() {
        let json = r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir"],"action":"SCMP_ACT_ERRNO"}]}"#;
        let x86 = compile(&p(json), Arch::X86_64, crate::caps::DEFAULT, (6, 8))
            .unwrap()
            .insns;
        assert_eq!(eval_args(&x86, 83, AUDIT_X86_64, NO_ARGS), RET_ERRNO | 1);
        assert_eq!(eval_args(&x86, 0, AUDIT_X86_64, NO_ARGS), RET_ALLOW);
        // i386 execve, an x32 call, an x86_64 call on an aarch64 filter.
        assert_eq!(eval_args(&x86, 11, 0x4000_0003, NO_ARGS), RET_ERRNO | 38);
        assert_eq!(
            eval_args(&x86, 0x4000_0000 | 83, AUDIT_X86_64, NO_ARGS),
            RET_ERRNO | 38
        );
        assert_eq!(
            eval_args(&arm(json), 221, AUDIT_X86_64, NO_ARGS),
            RET_ERRNO | 38
        );
    }

    #[test]
    fn calls_newer_than_the_profile_get_enosys_in_allow_lists() {
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{"names":["read","write","execve"],"action":"SCMP_ACT_ALLOW"}]}"#,
        );
        assert_eq!(call(&prog, 435, NO_ARGS), RET_ERRNO | 38);
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ERRNO | 1);
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdirat"],"action":"SCMP_ACT_ERRNO"}]}"#,
        );
        assert_eq!(call(&prog, 435, NO_ARGS), RET_ALLOW);
    }

    #[test]
    fn unknown_names_are_skipped_and_rules_like_the_default_left_out() {
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["no_such_call","mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO"}]}"#,
        );
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ERRNO | 1);
        let with = arm(r#"{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[
                {"names":["read"],"action":"SCMP_ACT_ALLOW"},
                {"names":["read"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}"#);
        let without = arm(
            r#"{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{"names":["read"],"action":"SCMP_ACT_ALLOW"}]}"#,
        );
        assert_eq!(with, without);
        // Another errno than the default's is a rule of its own.
        let other = arm(
            r#"{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{"names":["mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":13}]}"#,
        );
        assert_eq!(call(&other, 34, NO_ARGS), RET_ERRNO | 13);
    }

    #[test]
    fn two_unconditional_actions_for_one_call_are_refused() {
        let e = compile(
            &p(r#"{"defaultAction":"SCMP_ACT_KILL","syscalls":[
                {"names":["mkdirat"],"action":"SCMP_ACT_ALLOW"},
                {"names":["mkdirat"],"action":"SCMP_ACT_ERRNO"}]}"#),
            Arch::Aarch64,
            crate::caps::DEFAULT,
            (6, 8),
        )
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput);
        assert!(e.why.contains("mkdirat"), "{}", e.why);
        // The same action twice is fine.
        let prog = arm(r#"{"defaultAction":"SCMP_ACT_KILL","syscalls":[
                {"names":["mkdirat"],"action":"SCMP_ACT_ALLOW"},
                {"names":["mkdirat","read"],"action":"SCMP_ACT_ALLOW"}]}"#);
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ALLOW);
    }

    #[test]
    fn profiles_without_the_native_arch_are_refused() {
        let x86_only =
            p(r#"{"defaultAction":"SCMP_ACT_ALLOW","architectures":["SCMP_ARCH_X86_64"]}"#);
        let e = compile(&x86_only, Arch::Aarch64, crate::caps::DEFAULT, (6, 8)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput);
        assert!(e.why.contains("SCMP_ARCH_AARCH64"), "{}", e.why);
        assert!(compile(&x86_only, Arch::X86_64, crate::caps::DEFAULT, (6, 8)).is_ok());
        let mapped = p(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","archMap":[{"architecture":"SCMP_ARCH_ARM","subArchitectures":["SCMP_ARCH_AARCH64"]}]}"#,
        );
        assert!(compile(&mapped, Arch::Aarch64, crate::caps::DEFAULT, (6, 8)).is_ok());
    }

    #[test]
    fn long_programs_jump_far_and_too_long_ones_are_refused() {
        // `rules` conditional rules on read, each with 6 arguments, then write allowed.
        let profile = |rules: u64| {
            let rules: Vec<String> = (0..rules)
                .map(|r| {
                    let args: Vec<String> = (0..6)
                        .map(|i| {
                            format!(
                                r#"{{"index":{i},"value":{},"op":"SCMP_CMP_EQ"}}"#,
                                r * 10 + i
                            )
                        })
                        .collect();
                    format!(
                        r#"{{"names":["read"],"action":"SCMP_ACT_ALLOW","args":[{}]}}"#,
                        args.join(",")
                    )
                })
                .collect();
            p(&format!(
                r#"{{"defaultAction":"SCMP_ACT_ERRNO","syscalls":[{},{{"names":["write"],"action":"SCMP_ACT_ALLOW"}}]}}"#,
                rules.join(",")
            ))
        };
        let prog = compile(&profile(60), Arch::Aarch64, crate::caps::DEFAULT, (6, 8))
            .unwrap()
            .insns;
        assert!(prog.len() > 600, "{}", prog.len());
        let rule = |r: u64| {
            [
                r * 10,
                r * 10 + 1,
                r * 10 + 2,
                r * 10 + 3,
                r * 10 + 4,
                r * 10 + 5,
            ]
        };
        assert_eq!(call(&prog, 63, rule(0)), RET_ALLOW);
        assert_eq!(call(&prog, 63, rule(59)), RET_ALLOW);
        let mut wrong = rule(59);
        wrong[5] += 1;
        assert_eq!(call(&prog, 63, wrong), RET_ERRNO | 1);
        assert_eq!(call(&prog, 64, NO_ARGS), RET_ALLOW);
        assert_eq!(call(&prog, 34, NO_ARGS), RET_ERRNO | 1);
        let e = compile(&profile(200), Arch::Aarch64, crate::caps::DEFAULT, (6, 8)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput);
        assert!(e.why.contains("4096"), "{}", e.why);
    }

    #[test]
    fn flags_pass_through() {
        let profile = p(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","flags":["SECCOMP_FILTER_FLAG_LOG","SECCOMP_FILTER_FLAG_TSYNC"]}"#,
        );
        let prog = compile(&profile, Arch::Aarch64, crate::caps::DEFAULT, (6, 8)).unwrap();
        assert_eq!(prog.flags, 3);
    }

    #[test]
    fn an_unconditional_rule_wins_over_conditional_ones_like_libseccomp() {
        // Observed with runc 1.5.2 and crun 1.21 (libseccomp): `chmod 700` under these
        // profiles fails with EACCES in either rule order, as `chmod 755` does.
        let uncond = r#"{"names":["fchmodat"],"action":"SCMP_ACT_ERRNO","errnoRet":13}"#;
        let mode700 = r#""args":[{"index":2,"value":448,"op":"SCMP_CMP_EQ"}]"#;
        let eperm =
            format!(r#"{{"names":["fchmodat"],"action":"SCMP_ACT_ERRNO","errnoRet":1,{mode700}}}"#);
        let allow = format!(r#"{{"names":["fchmodat"],"action":"SCMP_ACT_ALLOW",{mode700}}}"#);
        for (default, cond) in [("SCMP_ACT_ALLOW", &eperm), ("SCMP_ACT_LOG", &allow)] {
            for rules in [format!("[{uncond},{cond}]"), format!("[{cond},{uncond}]")] {
                let prog = arm(&format!(
                    r#"{{"defaultAction":"{default}","syscalls":{rules}}}"#
                ));
                for mode in [448, 493] {
                    assert_eq!(
                        call(&prog, 53, [0, 0, mode, 0, 0, 0]),
                        RET_ERRNO | 13,
                        "{default} {rules} {mode}"
                    );
                }
            }
        }
    }

    #[test]
    fn errno_values_above_4095_are_refused() {
        for json in [
            r#"{"defaultAction":"SCMP_ACT_ERRNO","defaultErrnoRet":4096}"#,
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO","errnoRet":65536}]}"#,
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_TRACE","errnoRet":4096}]}"#,
        ] {
            let e = parse(json).unwrap_err();
            assert_eq!(e.kind, ErrorKind::InvalidInput, "{json}");
            assert!(e.why.contains("4095"), "{}", e.why);
        }
        let prog = arm(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["read"],"action":"SCMP_ACT_ERRNO","errnoRet":4095}]}"#,
        );
        assert_eq!(call(&prog, 63, NO_ARGS), RET_ERRNO | 4095);
    }
}

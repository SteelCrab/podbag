//! The checkpoint archive, in CRI-O's layout (`internal/lib/checkpoint.go`; the names from
//! checkpointctl's `lib/metadata.go`), so `checkpointctl` reads it: CRIU's images under
//! `checkpoint/`, the container's settings and changes beside them, and podbag's restore
//! data in `podbag.json`.

use super::mounts::ExternalMount;
use crate::spec::{ContainerSpec, Namespace};
use crate::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Component, Path, PathBuf};

/// CRIU's images.
pub const CHECKPOINT_DIR: &str = "checkpoint";
/// The container's identity and times ([`ConfigDump`]).
pub const CONFIG_DUMP: &str = "config.dump";
/// The container's settings as an OCI runtime spec ([`spec_dump`]).
pub const SPEC_DUMP: &str = "spec.dump";
/// The files the container added or changed, as a plain tar.
pub const ROOTFS_DIFF: &str = "rootfs-diff.tar";
/// The files the container removed (a JSON array of paths), when any.
pub const DELETED_FILES: &str = "deleted.files";
/// CRIU's log of the dump.
pub const DUMP_LOG: &str = "dump.log";
/// CRIU's log of the restore.
pub const RESTORE_LOG: &str = "restore.log";
/// CRIU's statistics of the dump.
pub const STATS_DUMP: &str = "stats-dump";
/// The container's log (CRI-O's name for it).
pub const LOG_FILE: &str = "io.kubernetes.cri-o.LogPath";
/// podbag's restore data ([`PodbagDump`]).
pub const PODBAG_DUMP: &str = "podbag.json";

/// Go's zero time: what checkpointctl reads for a time that was never set.
pub const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

/// `config.dump`: checkpointctl's `ContainerConfig`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ConfigDump {
    pub id: String,
    pub name: String,
    #[serde(
        rename = "rootfsImage",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub rootfs_image: String,
    #[serde(
        rename = "rootfsImageRef",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub rootfs_image_ref: String,
    #[serde(
        rename = "rootfsImageName",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub rootfs_image_name: String,
    pub runtime: String,
    /// RFC 3339; [`ZERO_TIME`] when unset.
    #[serde(rename = "createdTime")]
    pub created_time: String,
    #[serde(rename = "checkpointedTime")]
    pub checkpointed_time: String,
    #[serde(rename = "restoredTime")]
    pub restored_time: String,
    pub restored: bool,
}

/// RFC 3339 of a time in nanoseconds since 1970; [`ZERO_TIME`] for 0 or less.
pub fn time_of(ns: i64) -> String {
    if ns <= 0 {
        return ZERO_TIME.to_string();
    }
    crate::client::time::rfc3339((ns / 1_000_000_000) as u64, (ns % 1_000_000_000) as u32)
}

/// Whose namespace a container used.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One it joined: the pod's.
    Pod,
    /// The host's.
    Host,
    /// The container's own.
    Own,
}

/// The network, IPC and UTS namespaces the checkpointed container used.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Namespaces {
    pub net: Kind,
    pub ipc: Kind,
    pub uts: Kind,
}

impl Namespaces {
    /// The kinds of namespaces that a container with these settings uses.
    pub fn of(spec: &ContainerSpec) -> Namespaces {
        let kind = |ns: &Namespace| match ns {
            Namespace::Join { .. } => Kind::Pod,
            Namespace::Host => Kind::Host,
            Namespace::Own => Kind::Own,
        };
        Namespaces {
            // The network mode says that a container uses the host's network.
            net: if spec.network == crate::network::NetworkMode::Host {
                Kind::Host
            } else {
                kind(&spec.namespaces.net)
            },
            ipc: kind(&spec.namespaces.ipc),
            uts: kind(&spec.namespaces.uts),
        }
    }
}

/// The container's address on one of its bridge networks.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct NetworkAddress {
    pub network: String,
    pub ipv4: Ipv4Addr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<Ipv6Addr>,
}

/// `podbag.json`: what a restore needs beyond CRIU's images.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PodbagDump {
    /// 1.
    pub version: u32,
    /// The container had a terminal.
    pub tty: bool,
    /// `readlink /proc/<pid>/fd/{0,1,2}` at the dump.
    pub descriptors: Vec<String>,
    pub namespaces: Namespaces,
    /// The mounts that came from outside, in mount order.
    pub mounts: Vec<ExternalMount>,
    /// Its addresses, its primary network first (`eth0`, `eth1`, …). CRIU saves no links
    /// of a network namespace, and the processes may have sockets on these addresses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub networks: Vec<NetworkAddress>,
}

/// The archive's metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub config: ConfigDump,
    pub podbag: PodbagDump,
}

/// `spec.dump`: a reduced OCI runtime spec of the container, with `annotations`.
pub fn spec_dump(
    spec: &ContainerSpec,
    annotations: &BTreeMap<String, String>,
) -> serde_json::Value {
    use crate::volume::MountSource;
    use serde_json::json;
    let mounts: Vec<serde_json::Value> = spec
        .mounts
        .iter()
        .map(|m| {
            let (kind, source) = match &m.source {
                MountSource::Bind { path, .. } | MountSource::Volume { path, .. } => {
                    ("bind", path.clone())
                }
                MountSource::Tmpfs { .. } => ("tmpfs", "tmpfs".to_string()),
                MountSource::Nfs { name, .. } | MountSource::Driver { name, .. } => {
                    ("bind", name.clone())
                }
                // An image volume: the image it shows.
                MountSource::Image { digest, .. } => ("bind", digest.clone()),
            };
            let mut options = vec![if m.read_only { "ro" } else { "rw" }];
            if kind == "bind" {
                options.push("rbind");
            }
            json!({"destination": m.target, "type": kind, "source": source, "options": options})
        })
        .collect();
    let mut namespaces = vec![json!({"type": "mount"})];
    let net = match &spec.namespaces.net {
        Namespace::Join { path } => Some(json!({"type": "network", "path": path})),
        _ if spec.own_netns() => Some(json!({"type": "network"})),
        _ => None,
    };
    namespaces.extend(net);
    for (kind, ns) in [
        ("ipc", &spec.namespaces.ipc),
        ("uts", &spec.namespaces.uts),
        ("pid", &spec.namespaces.pid),
    ] {
        match ns {
            Namespace::Own => namespaces.push(json!({"type": kind})),
            Namespace::Join { path } => namespaces.push(json!({"type": kind, "path": path})),
            Namespace::Host => {}
        }
    }
    let env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
    json!({
        "ociVersion": "1.2.0",
        "process": {
            "terminal": spec.tty,
            "args": spec.command,
            "env": env,
            "cwd": spec.workdir.clone().unwrap_or_else(|| "/".to_string()),
        },
        "root": {"path": "rootfs"},
        "hostname": spec.hostname,
        "mounts": mounts,
        "annotations": annotations,
        "linux": {
            "namespaces": namespaces,
            "maskedPaths": spec.security.masked_paths.clone().unwrap_or_default(),
            "readonlyPaths": spec.security.readonly_paths.clone().unwrap_or_default(),
        },
    })
}

/// A file that is written as long as `check` allows it: a write fails with its error.
pub struct Checked<'a, W> {
    pub out: W,
    pub check: &'a dyn Fn() -> Result<()>,
}

impl<W: Write> Write for Checked<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        (self.check)().map_err(std::io::Error::other)?;
        self.out.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Tar every entry under `staging` (names relative to it, sorted) to `out`: written to
/// `<out>.part` (mode 0600, made new) and renamed over `out`. An error of `check` stops it,
/// and `out` is as it was.
pub fn write(staging: &Path, out: &Path, check: &dyn Fn() -> Result<()>) -> Result<()> {
    write_then(staging, out, check, &|_| Ok(()))
}

/// [`write`], with a last step before the rename: `complete` sees the whole new archive. An
/// error of it, too, leaves `out` as it was.
pub fn write_then(
    staging: &Path,
    out: &Path,
    check: &dyn Fn() -> Result<()>,
    complete: &dyn Fn(&std::fs::Metadata) -> std::io::Result<()>,
) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let failed = |e: &std::io::Error| {
        Error::io(
            format!("cannot write the checkpoint to {}", out.display()),
            e,
            "check the free disk space, and that the folder is there and writable",
        )
    };
    let mut entries = Vec::new();
    walk(staging, Path::new(""), &mut entries).map_err(|e| failed(&e))?;
    entries.sort();
    let mut part = out.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .map_err(|e| failed(&e))?;
    let written = (|| {
        let file = Checked { out: file, check };
        let mut tar = tar::Builder::new(std::io::BufWriter::new(file));
        tar.follow_symlinks(false);
        for rel in &entries {
            tar.append_path_with_name(staging.join(rel), rel)?;
        }
        let file = tar
            .into_inner()?
            .into_inner()
            .map_err(|e| e.into_error())?
            .out;
        file.sync_all()?;
        check().map_err(std::io::Error::other)?;
        complete(&file.metadata()?)?;
        std::fs::rename(&part, out)
    })();
    written.map_err(|e| {
        let _ = std::fs::remove_file(&part);
        check().err().unwrap_or_else(|| failed(&e))
    })
}

fn walk(base: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(base.join(rel))? {
        let entry = entry?;
        let path = rel.join(entry.file_name());
        let dir = entry.file_type()?.is_dir();
        out.push(path.clone());
        if dir {
            walk(base, &path, out)?;
        }
    }
    Ok(())
}

fn not_an_archive(archive: &Path, why: String) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        format!("{} is not a podbag checkpoint archive", archive.display()),
        why,
        "give the path of an archive that `crictl checkpoint` made with podbag",
    )
}

/// The open archive, read from its start.
fn from_start(
    file: &std::fs::File,
) -> std::io::Result<tar::Archive<std::io::BufReader<&std::fs::File>>> {
    use std::io::Seek;
    let mut at = file;
    at.seek(std::io::SeekFrom::Start(0))?;
    Ok(tar::Archive::new(std::io::BufReader::new(file)))
}

/// Read `config.dump` and `podbag.json` from the open archive `file` (which must have
/// `spec.dump` too). `archive` names it in errors.
pub fn read_meta(file: &std::fs::File, archive: &Path) -> Result<Meta> {
    let bad = |why: String| not_an_archive(archive, why);
    let mut tar = from_start(file).map_err(|e| bad(e.to_string()))?;
    let (mut config, mut podbag, mut spec) = (None, None, false);
    for entry in tar.entries().map_err(|e| bad(e.to_string()))? {
        let mut entry = entry.map_err(|e| bad(e.to_string()))?;
        let name = entry.path().map_err(|e| bad(e.to_string()))?.into_owned();
        let slot = match name.to_str() {
            Some(CONFIG_DUMP) => &mut config,
            Some(PODBAG_DUMP) => &mut podbag,
            Some(SPEC_DUMP) => {
                spec = true;
                continue;
            }
            _ => continue,
        };
        let mut text = Vec::new();
        entry
            .by_ref()
            .take(1 << 20)
            .read_to_end(&mut text)
            .map_err(|e| bad(e.to_string()))?;
        *slot = Some(text);
    }
    let (Some(config), Some(podbag), true) = (config, podbag, spec) else {
        return Err(bad(format!(
            "it lacks {CONFIG_DUMP}, {SPEC_DUMP} or {PODBAG_DUMP}"
        )));
    };
    let config: ConfigDump =
        serde_json::from_slice(&config).map_err(|e| bad(format!("{CONFIG_DUMP}: {e}")))?;
    let podbag: PodbagDump =
        serde_json::from_slice(&podbag).map_err(|e| bad(format!("{PODBAG_DUMP}: {e}")))?;
    if podbag.version != 1 {
        return Err(bad(format!(
            "{PODBAG_DUMP} has version {}, this podbag reads 1",
            podbag.version
        )));
    }
    Ok(Meta { config, podbag })
}

/// Unpack the open archive `file` into `dest` (made new, mode 0700). Only regular files
/// and directories with plain relative names are accepted. `archive` names it in errors.
pub fn unpack(file: &std::fs::File, archive: &Path, dest: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let failed = |e: std::io::Error| {
        Error::io(
            format!("cannot unpack {}", archive.display()),
            &e,
            "check the free disk space",
        )
    };
    let refuse = |name: &Path| {
        not_an_archive(
            archive,
            format!("it has an entry podbag does not unpack: {}", name.display()),
        )
    };
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(dest)
        .map_err(failed)?;
    let mut tar = from_start(file).map_err(failed)?;
    for entry in tar.entries().map_err(failed)? {
        let mut entry = entry.map_err(failed)?;
        let name = entry.path().map_err(failed)?.into_owned();
        let plain = name.components().all(|c| matches!(c, Component::Normal(_)));
        let kind = entry.header().entry_type();
        if !plain || !(kind.is_file() || kind.is_dir()) {
            return Err(refuse(&name));
        }
        let to = dest.join(&name);
        if kind.is_dir() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&to)
                .map_err(failed)?;
            continue;
        }
        if let Some(parent) = to.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(failed)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&to)
            .map_err(failed)?;
        std::io::copy(&mut entry, &mut out).map_err(failed)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ConfigDump {
        ConfigDump {
            id: "abc".into(),
            name: "c".into(),
            rootfs_image: "docker.io/library/busybox:1.36".into(),
            rootfs_image_ref: "sha256:1".into(),
            rootfs_image_name: "docker.io/library/busybox:1.36".into(),
            runtime: "podbag".into(),
            created_time: time_of(1_700_000_000_000_000_000),
            checkpointed_time: time_of(1_700_000_100_000_000_000),
            restored_time: time_of(0),
            restored: false,
        }
    }

    fn podbag() -> PodbagDump {
        PodbagDump {
            version: 1,
            tty: false,
            descriptors: vec!["/dev/null".into(), "pipe:[1]".into(), "pipe:[2]".into()],
            namespaces: Namespaces {
                net: Kind::Host,
                ipc: Kind::Pod,
                uts: Kind::Host,
            },
            mounts: vec![ExternalMount {
                key: "/data".into(),
                source: "/srv/data".into(),
                dir: true,
                from_spec: true,
            }],
            networks: Vec::new(),
        }
    }

    #[test]
    fn namespaces_are_named_by_whose_they_are() {
        use crate::network::NetworkMode;
        let kinds = |spec: &ContainerSpec| {
            let n = Namespaces::of(spec);
            (n.net, n.ipc, n.uts)
        };
        let mut spec = crate::spec::spec_fixture();
        spec.network = NetworkMode::Bridge {
            network: "podbag".into(),
        };
        assert_eq!(kinds(&spec), (Kind::Own, Kind::Own, Kind::Own));
        spec.network = NetworkMode::None;
        assert_eq!(kinds(&spec), (Kind::Own, Kind::Own, Kind::Own));
        spec.network = NetworkMode::Host;
        spec.namespaces.uts = Namespace::Host;
        assert_eq!(kinds(&spec), (Kind::Host, Kind::Own, Kind::Host));
        // A pod's.
        let join = Namespace::Join {
            path: "/run/ns".into(),
        };
        spec.network = NetworkMode::None;
        spec.namespaces.net = join.clone();
        spec.namespaces.ipc = join;
        assert_eq!(kinds(&spec), (Kind::Pod, Kind::Pod, Kind::Host));
    }

    #[test]
    fn restore_data_of_older_archives_is_read() {
        // podbag.json as podbag 0.6.1 wrote it.
        let old = r#"{"version":1,"tty":false,"descriptors":["/dev/null"],
            "namespaces":{"net":"pod","ipc":"host","uts":"pod"},"mounts":[]}"#;
        let read: PodbagDump = serde_json::from_str(old).unwrap();
        assert_eq!(read.namespaces.net, Kind::Pod);
        assert!(read.networks.is_empty());
        // Nothing new is written where there is nothing to say.
        let text = serde_json::to_string(&read).unwrap();
        assert!(!text.contains("networks"), "{text}");
        let mut own = podbag();
        own.namespaces.net = Kind::Own;
        own.networks = vec![NetworkAddress {
            network: "app".into(),
            ipv4: Ipv4Addr::new(10, 78, 1, 2),
            ipv6: None,
        }];
        let value = serde_json::to_value(&own).unwrap();
        assert_eq!(value["namespaces"]["net"], "own");
        assert_eq!(
            value["networks"],
            serde_json::json!([{"network": "app", "ipv4": "10.78.1.2"}])
        );
        assert_eq!(serde_json::from_value::<PodbagDump>(value).unwrap(), own);
    }

    #[test]
    fn config_dump_has_checkpointctl_names() {
        let value = serde_json::to_value(config()).unwrap();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "checkpointedTime",
                "createdTime",
                "id",
                "name",
                "restored",
                "restoredTime",
                "rootfsImage",
                "rootfsImageName",
                "rootfsImageRef",
                "runtime",
            ]
        );
        assert_eq!(value["restoredTime"], ZERO_TIME);
        let mut bare = config();
        bare.rootfs_image.clear();
        let value = serde_json::to_value(bare).unwrap();
        assert!(value.get("rootfsImage").is_none());
    }

    #[test]
    fn spec_dump_carries_annotations_and_mounts() {
        let mut spec = crate::spec::spec_fixture();
        spec.mounts = vec![crate::volume::Mount {
            source: crate::volume::MountSource::Bind {
                path: "/srv/data".into(),
                propagation: Default::default(),
                shallow_ro: false,
            },
            target: "/data".into(),
            read_only: false,
            copy_up: false,
        }];
        let annotations = BTreeMap::from([("io.kubernetes.pod.name".into(), "p".into())]);
        let value = spec_dump(&spec, &annotations);
        assert_eq!(value["annotations"]["io.kubernetes.pod.name"], "p");
        assert_eq!(value["mounts"][0]["destination"], "/data");
        assert_eq!(value["mounts"][0]["source"], "/srv/data");
    }

    #[test]
    fn an_archive_round_trips() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let staging = tmp.path().join("staging");
        std::fs::create_dir_all(staging.join(CHECKPOINT_DIR)).unwrap();
        std::fs::write(
            staging.join(CONFIG_DUMP),
            serde_json::to_vec(&config()).unwrap(),
        )
        .unwrap();
        std::fs::write(staging.join(SPEC_DUMP), "{}").unwrap();
        std::fs::write(
            staging.join(PODBAG_DUMP),
            serde_json::to_vec(&podbag()).unwrap(),
        )
        .unwrap();
        std::fs::write(staging.join("checkpoint/inventory.img"), b"img").unwrap();
        let out = tmp.path().join("ck.tar");
        write(&staging, &out, &|| Ok(())).unwrap();
        let file = std::fs::File::open(&out).unwrap();
        let meta = read_meta(&file, &out).unwrap();
        assert_eq!(meta.config, config());
        assert_eq!(meta.podbag, podbag());
        let mode = std::fs::metadata(&out).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(!tmp.path().join("ck.tar.part").exists());
        // One that is stopped, at any moment, leaves the last one.
        let before = std::fs::read(&out).unwrap();
        std::fs::write(staging.join("checkpoint/inventory.img"), b"new").unwrap();
        for allowed in 0.. {
            let left = std::cell::Cell::new(allowed);
            let check = || match left.get() {
                0 => Err(Error::new(ErrorKind::Runtime, "stopped", "enough", "none")),
                n => {
                    left.set(n - 1);
                    Ok(())
                }
            };
            let stopped = write(&staging, &out, &check);
            assert!(!tmp.path().join("ck.tar.part").exists());
            let Err(e) = stopped else {
                assert!(allowed > 1, "it did not ask");
                break;
            };
            assert_eq!(e.what, "stopped");
            assert_eq!(std::fs::read(&out).unwrap(), before);
        }
        // So does one whose last step fails; that step sees the whole new one.
        let before = std::fs::read(&out).unwrap();
        std::fs::write(staging.join("checkpoint/inventory.img"), b"newer").unwrap();
        let seen = std::cell::Cell::new(0);
        let fail = |archive: &std::fs::Metadata| {
            seen.set(archive.len());
            Err(std::io::Error::other("no record"))
        };
        let failed = write_then(&staging, &out, &|| Ok(()), &fail).unwrap_err();
        assert!(failed.why.contains("no record"), "{failed:?}");
        assert_eq!(std::fs::read(&out).unwrap(), before);
        assert!(!tmp.path().join("ck.tar.part").exists());
        std::fs::write(staging.join("checkpoint/inventory.img"), b"img").unwrap();
        write_then(&staging, &out, &|| Ok(()), &|archive| {
            assert_eq!(archive.len(), seen.get());
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::metadata(&out).unwrap().len(), seen.get());
        let file = std::fs::File::open(&out).unwrap();
        let dest = tmp.path().join("unpacked");
        unpack(&file, &out, &dest).unwrap();
        assert_eq!(
            std::fs::read(dest.join("checkpoint/inventory.img")).unwrap(),
            b"img"
        );
    }

    #[test]
    fn unpack_refuses_links_and_parent_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("link.tar");
        {
            let mut tar = tar::Builder::new(std::fs::File::create(&link).unwrap());
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            tar.append_link(&mut header, "evil", "/etc").unwrap();
            tar.finish().unwrap();
        }
        let parent = tmp.path().join("parent.tar");
        {
            // tar::Builder refuses `..`: write the name into the header by hand.
            let mut header = tar::Header::new_old();
            header.as_old_mut().name[..4].copy_from_slice(b"../x");
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(1);
            header.set_mode(0o644);
            header.set_cksum();
            let mut tar = tar::Builder::new(std::fs::File::create(&parent).unwrap());
            tar.append(&header, &b"x"[..]).unwrap();
            tar.finish().unwrap();
        }
        for (i, archive) in [link, parent].iter().enumerate() {
            let dest = tmp.path().join(format!("dest{i}"));
            let file = std::fs::File::open(archive).unwrap();
            let err = unpack(&file, archive, &dest).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidInput, "{err:?}");
        }
        assert!(!tmp.path().join("x").exists());
        assert!(!tmp.path().join("dest0/evil").exists());
    }
}

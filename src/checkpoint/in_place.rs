//! The restore of a container in its own place (`podbag restore`): the same container, with
//! the processes, the addresses and the files of its last checkpoint.
//!
//! The shim does it as one of its starts. Until the container runs, its old writable layer
//! waits in `restore.work` in the container's folder: whatever ends the restore, the next
//! one that holds the shim lock finds it there and puts it back. Nothing about the restore
//! is in the container's settings, so the next start runs its command.

use super::archive::{NetworkAddress, RESTORE_LOG};
use super::restore;
use crate::network::{FixedAddresses, FixedByNetwork};
use crate::paths::Dirs;
use crate::spec::{ContainerSpec, RestoreFrom, Rootfs};
use crate::{Error, ErrorKind, Result, cgroup, state};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// In the container's folder: the unpacked checkpoint, and the old layer. (The folder of a
/// container that `podbag cri` makes from an archive is `restore`.)
const WORK: &str = "restore.work";
/// In `WORK`: the old layer, while the restore can still fail.
const OLD: &str = "upper";
/// In `WORK`: the old layer, once the container runs without it.
const REPLACED: &str = "replaced";

/// How long the processes that a broken restore left may take to end.
const LEFTOVER_LIMIT: Duration = Duration::from_secs(5);

fn work_dir(dirs: &Dirs, id: &str) -> PathBuf {
    dirs.container_dir(id).join(WORK)
}

/// Whether this start of the container is a restore in its own place.
fn is_one(spec: &ContainerSpec) -> bool {
    spec.restore
        .as_ref()
        .is_some_and(|from| Path::new(&from.dir).file_name() == Some(WORK.as_ref()))
}

/// Why container `spec` cannot be restored.
fn refuse(
    spec: &ContainerSpec,
    kind: ErrorKind,
    why: impl Into<String>,
    next: impl Into<String>,
) -> Error {
    Error::new(
        kind,
        format!("cannot restore container {}", spec.name),
        why,
        next,
    )
}

fn layer(spec: &ContainerSpec) -> Result<&Path> {
    match &spec.rootfs {
        Rootfs::Overlay { upper, .. } => Ok(Path::new(upper)),
        Rootfs::Dir { .. } => Err(refuse(
            spec,
            ErrorKind::Unsupported,
            "its root filesystem is a folder, not an image",
            "run the container from an image",
        )),
    }
}

/// End what a restore that did not come to its end left of the container's processes: nobody
/// watches them, and they write to a layer that goes. Nothing to do without such a restore.
pub(crate) fn end_leftovers(dirs: &Dirs, spec: &ContainerSpec) {
    if work_dir(dirs, &spec.id).join(OLD).exists()
        && let cgroup::Placement::Direct { parent } = &spec.cgroup
    {
        let group = Path::new(parent).join(&spec.id);
        cgroup::kill_all(&group);
        cgroup::wait_empty(&group, LEFTOVER_LIMIT);
        cgroup::remove_dir(&group);
    }
}

/// Clean up after a restore that did not come to its end: end what is left of its processes
/// and put the old layer back. For whoever holds the shim lock of a container that does not
/// run; it does nothing when there was no such restore, and can be repeated.
pub(crate) fn recover(dirs: &Dirs, spec: &ContainerSpec) -> Result<()> {
    let work = work_dir(dirs, &spec.id);
    let failed = |e: std::io::Error| {
        Error::io(
            format!(
                "cannot bring back the files of container {} after a broken restore",
                spec.name
            ),
            &e,
            format!("look at {}, then try again", work.display()),
        )
    };
    if !work.try_exists().map_err(failed)? {
        return Ok(());
    }
    let old = work.join(OLD);
    if old.try_exists().map_err(failed)? {
        end_leftovers(dirs, spec);
        let upper = layer(spec)?;
        remove(upper).map_err(failed)?;
        std::fs::rename(&old, upper).map_err(failed)?;
    }
    remove_image_mounts(&dirs.container_dir(&spec.id));
    remove(&work).map_err(failed)
}

/// [`recover`] after a restore of this shim's own that failed, at whatever step.
pub(crate) fn undo(dirs: &Dirs, spec: &ContainerSpec) -> Result<()> {
    let work = work_dir(dirs, &spec.id);
    match std::fs::rename(work.join(REPLACED), work.join(OLD)) {
        Ok(()) => {}
        // It failed before `commit`.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(Error::io(
                format!("cannot bring back the files of container {}", spec.name),
                &e,
                format!("look at {}", work.display()),
            ));
        }
    }
    recover(dirs, spec)
}

fn remove(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Make this start of the container a restore of its checkpoint: unpack it, move the old
/// layer aside, and ask for the addresses that the processes had. `spec` is the shim's copy
/// of the settings. After an error, [`undo`] brings back what was there.
pub(crate) fn prepare(dirs: &Dirs, spec: &mut ContainerSpec) -> Result<()> {
    let upper = layer(spec)?.to_path_buf();
    // Its log is the last restore's, or none is there.
    let _ = std::fs::remove_file(dirs.container_dir(&spec.id).join(RESTORE_LOG));
    super::criu::binary()?;
    restore::check_target(spec)?;
    let archive = super::archive_path(dirs, &spec.id);
    let file = restore::open_trusted(&archive)?;
    let dump = super::archive::read_meta(&file, &archive)?.podbag;
    if dump.namespaces != super::archive::Namespaces::of(spec) || dump.tty != spec.tty {
        return Err(refuse(
            spec,
            ErrorKind::Conflict,
            "its checkpoint is of a container with other settings (its terminal, or its \
             network, IPC or UTS namespace)",
            "make the container again with the settings that it had",
        ));
    }
    let fixed = addresses(dirs, spec, &dump.networks)?;

    let work = work_dir(dirs, &spec.id);
    super::archive::unpack(&file, &archive, &work)?;
    set_aside(&upper, &work.join(OLD)).map_err(|e| {
        Error::io(
            format!("cannot restore container {}", spec.name),
            &e,
            "check the permissions of the podbag data directory",
        )
    })?;
    spec.fixed_addresses.extend(fixed);
    spec.restore = Some(RestoreFrom {
        dir: work.to_string_lossy().into_owned(),
    });
    Ok(())
}

/// Move the layer `upper` to `aside`, and make an empty one with the mode and the owner of
/// the root directory in its place.
fn set_aside(upper: &Path, aside: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let root = std::fs::symlink_metadata(upper)?;
    std::fs::rename(upper, aside)?;
    std::fs::create_dir(upper)?;
    std::os::unix::fs::lchown(upper, Some(root.uid()), Some(root.gid()))?;
    std::fs::set_permissions(upper, root.permissions())
}

/// The addresses that the processes had, for the container's networks. Their sockets are
/// bound to them, so no other address will do.
fn addresses(
    dirs: &Dirs,
    spec: &ContainerSpec,
    saved: &[NetworkAddress],
) -> Result<FixedByNetwork> {
    let was: Vec<&str> = saved.iter().map(|a| a.network.as_str()).collect();
    let is = spec.bridge_networks();
    // The first network is `eth0`, the next `eth1`. One that came after them does no harm.
    if !is.starts_with(&was) {
        return Err(refuse(
            spec,
            ErrorKind::Conflict,
            format!(
                "its processes were on the networks {}, and it is on {} now",
                was.join(", "),
                if is.is_empty() {
                    "none".to_string()
                } else {
                    is.join(", ")
                }
            ),
            "connect it to the networks that it had, in that order (`podbag network connect`)",
        ));
    }
    if saved.is_empty() {
        return Ok(FixedByNetwork::new());
    }
    // What an interrupted start of its own may hold still.
    crate::network::release_container(dirs, &spec.id, &[])?;
    let mut fixed = FixedByNetwork::new();
    for address in saved {
        let network = &address.network;
        let wanted = FixedAddresses {
            ipv4: Some(address.ipv4),
            ipv6: address.ipv6,
        };
        let net = crate::network::get_in(dirs, network)?;
        if net.check_addresses(wanted).is_err() {
            return Err(refuse(
                spec,
                ErrorKind::Conflict,
                format!(
                    "its address on network {network} was {}, which is not an address of \
                     that network now",
                    shown(address)
                ),
                format!(
                    "make the network {network} again with the subnet that it had (`podbag \
                     network create --subnet`)"
                ),
            ));
        }
        // Its ID and its name.
        let holder = || -> Result<Option<(String, String)>> {
            let all = crate::network::endpoints(dirs, network)?;
            let held = all.into_iter().find(|(_, _, held)| {
                held.ipv4 == address.ipv4 || address.ipv6.is_some() && held.ipv6 == address.ipv6
            });
            Ok(held.map(|(id, name, _)| (id, name)))
        };
        if let Some((id, _)) = holder()? {
            // A container that ended with its shim holds its address until someone looks
            // at it. Its state may be unreadable: then the address stays taken.
            let _ = state::reconcile(dirs, &id);
        }
        if let Some((_, name)) = holder()? {
            return Err(refuse(
                spec,
                ErrorKind::Conflict,
                format!(
                    "its address on network {network} was {}, and container {name} has that \
                     address now",
                    shown(address)
                ),
                format!("stop container {name}, then try again"),
            ));
        }
        fixed.insert(network.clone(), wanted);
    }
    Ok(fixed)
}

fn shown(address: &NetworkAddress) -> String {
    match address.ipv6 {
        Some(ipv6) => format!("{} and {ipv6}", address.ipv4),
        None => address.ipv4.to_string(),
    }
}

/// The restored container runs: from here on, its new layer is the one that counts.
/// Nothing to do for another start.
pub(crate) fn commit(dirs: &Dirs, spec: &ContainerSpec) -> Result<()> {
    if !is_one(spec) {
        return Ok(());
    }
    let work = work_dir(dirs, &spec.id);
    std::fs::rename(work.join(OLD), work.join(REPLACED)).map_err(|e| {
        Error::io(
            format!("cannot restore container {}", spec.name),
            &e,
            "check the podbag data directory",
        )
    })
}

/// What `e`, the error of a restore, means for the container; CRIU's log is kept beside its
/// settings. The error of another start stays as it is.
pub(crate) fn explained(dirs: &Dirs, spec: &ContainerSpec, e: Error) -> Error {
    if !is_one(spec) {
        return e;
    }
    let kept = dirs.container_dir(&spec.id).join(RESTORE_LOG);
    let log = std::fs::rename(work_dir(dirs, &spec.id).join(RESTORE_LOG), &kept);
    let next = match log {
        Ok(()) => {
            format!(
                "the container is as it was; CRIU's log is in {}",
                kept.display()
            )
        }
        // CRIU did not get to its work.
        Err(_) => e.next,
    };
    let why = match cause(&e.why) {
        Some(cause) => format!("{cause}\n{}: {}", e.what, e.why),
        None => format!("{}: {}", e.what, e.why),
    };
    refuse(spec, e.kind, why, next)
}

/// Common reasons in CRIU's words, and in ours.
fn cause(log: &str) -> Option<&'static str> {
    [
        (
            "has bad size",
            "a file on a volume that a process had open has another size than at the \
             checkpoint",
        ),
        (
            "has bad mode",
            "a file on a volume that a process had open has another mode than at the \
             checkpoint",
        ),
        (
            "Address already in use",
            "a port that a process listened on is in use on the host",
        ),
    ]
    .into_iter()
    .find_map(|(theirs, ours)| log.contains(theirs).then_some(ours))
}

/// After a restore that succeeded: remove the unpacked checkpoint and the replaced layer.
/// What stays behind is removed by the next start.
pub(crate) fn clean(dirs: &Dirs, id: &str) {
    remove_image_mounts(&dirs.container_dir(id));
    let _ = remove(&work_dir(dirs, id));
}

/// Remove the folders where a restore mounted the image volumes, in a mount namespace that
/// is gone. Never what is below them: it would be an image's.
fn remove_image_mounts(folder: &Path) {
    let images = restore::images_dir(folder);
    for image in std::fs::read_dir(&images).into_iter().flatten().flatten() {
        let _ = std::fs::remove_dir(image.path());
    }
    let _ = std::fs::remove_dir(images);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{Endpoint, NetworkMode};
    use std::os::unix::fs::PermissionsExt;

    /// The folder of a container that has a changed layer, and its settings.
    fn container(tmp: &Path) -> (Dirs, ContainerSpec) {
        let dirs = Dirs {
            data: tmp.join("data"),
            runtime: tmp.join("run"),
            config: tmp.join("cfg"),
        };
        let mut spec = crate::spec::spec_fixture();
        let folder = dirs.container_dir(&spec.id);
        let sub = |name: &str| folder.join(name).display().to_string();
        spec.rootfs = Rootfs::Overlay {
            lower: "/image".into(),
            upper: sub("upper"),
            work: sub("work"),
            merged: sub("merged"),
            data: None,
        };
        std::fs::create_dir_all(sub("upper")).unwrap();
        std::fs::write(folder.join("upper/old"), "").unwrap();
        (dirs, spec)
    }

    /// The names in `dir`.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// As `prepare` leaves it: the old layer aside, and a file in the new one.
    fn restoring(dirs: &Dirs, spec: &mut ContainerSpec) {
        let work = work_dir(dirs, &spec.id);
        std::fs::create_dir(&work).unwrap();
        let upper = layer(spec).unwrap().to_path_buf();
        set_aside(&upper, &work.join(OLD)).unwrap();
        std::fs::write(upper.join("new"), "").unwrap();
        spec.restore = Some(RestoreFrom {
            dir: work.display().to_string(),
        });
    }

    #[test]
    fn the_old_layer_comes_back_after_each_step() {
        let tmp = tempfile::tempdir().unwrap();
        let (dirs, mut spec) = container(tmp.path());
        let folder = dirs.container_dir(&spec.id);
        let as_before = || {
            assert_eq!(names(&folder), ["upper"]);
            assert_eq!(names(&folder.join("upper")), ["old"]);
        };
        // No restore was there.
        recover(&dirs, &spec).unwrap();
        as_before();
        // It ended while the checkpoint was unpacked.
        std::fs::create_dir(folder.join(WORK)).unwrap();
        recover(&dirs, &spec).unwrap();
        as_before();
        // The old layer was aside, and the new one was not made yet.
        std::fs::create_dir(folder.join(WORK)).unwrap();
        std::fs::rename(folder.join("upper"), folder.join(WORK).join(OLD)).unwrap();
        recover(&dirs, &spec).unwrap();
        as_before();
        // Processes ran in the new layer.
        restoring(&dirs, &mut spec);
        assert_eq!(names(&folder.join("upper")), ["new"]);
        recover(&dirs, &spec).unwrap();
        as_before();
        // The keeper did not take the container.
        restoring(&dirs, &mut spec);
        commit(&dirs, &spec).unwrap();
        undo(&dirs, &spec).unwrap();
        as_before();
    }

    #[test]
    fn the_new_layer_stays_once_the_container_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let (dirs, mut spec) = container(tmp.path());
        let folder = dirs.container_dir(&spec.id);
        restoring(&dirs, &mut spec);
        commit(&dirs, &spec).unwrap();
        // The command that removes the rest was killed: the next start does it.
        recover(&dirs, &spec).unwrap();
        assert_eq!(names(&folder), ["upper"]);
        assert_eq!(names(&folder.join("upper")), ["new"]);
        // The rest, with where the image volumes were: what is in them stays.
        restoring(&dirs, &mut spec);
        commit(&dirs, &spec).unwrap();
        std::fs::create_dir_all(folder.join("restore-images/0")).unwrap();
        std::fs::create_dir_all(folder.join("restore-images/1/of-the-image")).unwrap();
        clean(&dirs, &spec.id);
        assert_eq!(names(&folder), ["restore-images", "upper"]);
        assert_eq!(names(&folder.join("restore-images")), ["1"]);
    }

    #[test]
    fn the_new_layer_has_the_mode_of_the_old_one() {
        let tmp = tempfile::tempdir().unwrap();
        let (upper, aside) = (tmp.path().join("upper"), tmp.path().join("aside"));
        std::fs::create_dir(&upper).unwrap();
        std::fs::set_permissions(&upper, std::fs::Permissions::from_mode(0o1711)).unwrap();
        set_aside(&upper, &aside).unwrap();
        let mode = std::fs::metadata(&upper).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o1711);
    }

    #[test]
    fn a_restore_for_the_cri_is_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let (dirs, mut spec) = container(tmp.path());
        let folder = dirs.container_dir(&spec.id);
        spec.restore = Some(RestoreFrom {
            dir: folder.join("restore").display().to_string(),
        });
        commit(&dirs, &spec).unwrap();
        let e = Error::new(ErrorKind::Runtime, "CRIU failed", "why", "see the log");
        assert_eq!(explained(&dirs, &spec, e.clone()), e);
    }

    #[test]
    fn a_failure_is_explained_and_its_log_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let (dirs, mut spec) = container(tmp.path());
        let folder = dirs.container_dir(&spec.id);
        restoring(&dirs, &mut spec);
        let log = "Error (criu/files-reg.c:2353): File data/f has bad size 2 (expect 1)";
        let e = Error::new(ErrorKind::Runtime, "CRIU failed", log, "see the log");
        // CRIU did not run: no log.
        let early = explained(&dirs, &spec, e.clone());
        assert_eq!(early.next, "see the log");
        std::fs::write(folder.join(WORK).join(RESTORE_LOG), log).unwrap();
        let e = explained(&dirs, &spec, e);
        assert_eq!(e.what, format!("cannot restore container {}", spec.name));
        assert!(e.why.starts_with("a file on a volume"), "{e:?}");
        assert!(e.why.contains("CRIU failed: Error"), "{e:?}");
        assert!(e.next.contains(folder.join(RESTORE_LOG).to_str().unwrap()));
        undo(&dirs, &spec).unwrap();
        assert_eq!(names(&folder), [RESTORE_LOG, "upper"]);
    }

    #[test]
    fn the_saved_addresses_are_asked_for() {
        let tmp = tempfile::tempdir().unwrap();
        let (dirs, mut spec) = container(tmp.path());
        let bridge = |network: &str| NetworkMode::Bridge {
            network: network.into(),
        };
        crate::network::create_in(&dirs, "app", Some("10.246.201.0/24"), &[]).unwrap();
        crate::network::create_in(&dirs, "back", Some("10.246.202.0/24"), &[]).unwrap();
        let at = |network: &str, ip: &str| NetworkAddress {
            network: network.into(),
            ipv4: ip.parse().unwrap(),
            ipv6: None,
        };
        let saved = [at("app", "10.246.201.7")];
        spec.network = bridge("app");
        let fixed = addresses(&dirs, &spec, &saved).unwrap();
        assert_eq!(fixed["app"].ipv4, Some(saved[0].ipv4));
        // A second network came later.
        spec.extra_networks = vec![crate::spec::Attachment {
            network: "back".into(),
            aliases: Vec::new(),
        }];
        assert_eq!(addresses(&dirs, &spec, &saved).unwrap(), fixed);
        assert!(addresses(&dirs, &spec, &[]).unwrap().is_empty());

        let refused = |spec: &ContainerSpec, saved: &[NetworkAddress], why: &str| {
            let e = addresses(&dirs, spec, saved).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Conflict);
            assert!(e.why.contains(why), "{e:?}");
        };
        // Another order of the networks is another `eth0`.
        let both = [at("back", "10.246.202.7"), at("app", "10.246.201.7")];
        refused(
            &spec,
            &both,
            "on the networks back, app, and it is on app, back",
        );
        spec.extra_networks.clear();
        refused(&spec, &both[..1], "it is on app now");
        spec.network = NetworkMode::None;
        refused(&spec, &saved, "it is on none now");
        spec.network = bridge("app");
        refused(
            &spec,
            &[at("app", "10.99.0.7")],
            "not an address of that network",
        );
        spec.network = bridge("gone");
        let e = addresses(&dirs, &spec, &[at("gone", "10.99.0.7")]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);

        // Another container has it. Its own old entry does not count.
        spec.network = bridge("app");
        let join = |id: &str, name: &str| {
            let endpoint = Endpoint {
                name,
                hostname: name,
                aliases: &[],
                networks: &[],
                extra_hosts: &[],
                fixed: fixed["app"],
            };
            crate::network::join(&dirs, "app", id, &endpoint).unwrap();
        };
        join(&spec.id, &spec.name);
        addresses(&dirs, &spec, &saved).unwrap();
        join(&"f".repeat(64), "db");
        refused(
            &spec,
            &saved,
            "10.246.201.7, and container db has that address",
        );
    }
}

//! Runtime handlers: the names a Kubernetes RuntimeClass gives as its `handler`.
//!
//! The empty name `""` is podbag itself, always. `podbag cri serve --runtime-handlers
//! <file>` adds more from a JSON file: podbag under another name (`podbag`), or an
//! external OCI runtime such as runc or crun (`oci`).

use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::mapping::{self, CgroupDriver};
use super::pb;
use crate::spec::OciRuntime;
use crate::{Error, ErrorKind};

/// The runtime handlers of `podbag cri serve`: `""` first, then the file's in order.
#[derive(Debug, Clone)]
pub struct Handlers {
    list: Vec<Handler>,
}

/// One runtime handler.
#[derive(Debug, Clone, PartialEq)]
pub struct Handler {
    pub name: String,
    pub kind: Kind,
}

/// What runs the containers of a handler.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// podbag's own runtime.
    Podbag,
    /// An external OCI runtime with the runc command line.
    Oci(OciHandler),
}

/// An external OCI runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct OciHandler {
    /// The runtime's program (absolute).
    pub path: PathBuf,
    /// `--root`: where the runtime keeps its state; None: `<runtime dir>/oci/<name>`.
    pub root: Option<PathBuf>,
    /// Global flags put before every subcommand.
    pub args: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    handlers: Vec<RawHandler>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHandler {
    name: String,
    kind: String,
    path: Option<PathBuf>,
    root: Option<PathBuf>,
    #[serde(default)]
    args: Vec<String>,
}

fn file_error(file: &Path, why: impl Into<String>) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        format!("cannot read the runtime handlers in {}", file.display()),
        why,
        "fix the file given to --runtime-handlers",
    )
}

/// A RuntimeClass `handler` is a DNS label: 1–63 of `a-z 0-9 -`, no `-` at the ends.
fn dns_label(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

impl Handlers {
    /// Only podbag's own handler, `""`.
    pub fn builtin() -> Handlers {
        Handlers {
            list: vec![Handler {
                name: String::new(),
                kind: Kind::Podbag,
            }],
        }
    }

    /// The handlers in a file's text. No file-system checks.
    pub fn parse(text: &str, file: &Path) -> crate::Result<Handlers> {
        let raw: RawFile =
            serde_json::from_str(text).map_err(|e| file_error(file, e.to_string()))?;
        let mut handlers = Handlers::builtin();
        for (i, r) in raw.handlers.into_iter().enumerate() {
            let entry = format!("handler {} ({:?})", i + 1, r.name);
            if !dns_label(&r.name) {
                return Err(file_error(
                    file,
                    format!(
                        "{entry}: a name is a DNS label: 1 to 63 of a-z, 0-9 and -, with no - at the ends"
                    ),
                ));
            }
            if handlers.list.iter().any(|h| h.name == r.name) {
                return Err(file_error(file, format!("{entry} is named twice")));
            }
            let kind = match r.kind.as_str() {
                "podbag" => {
                    if r.path.is_some() || r.root.is_some() || !r.args.is_empty() {
                        return Err(file_error(
                            file,
                            format!("{entry}: a podbag handler has only a name and a kind"),
                        ));
                    }
                    Kind::Podbag
                }
                "oci" => {
                    let Some(path) = r.path else {
                        return Err(file_error(
                            file,
                            format!("{entry}: an oci handler needs the path of its runtime"),
                        ));
                    };
                    for (field, p) in [("path", Some(&path)), ("root", r.root.as_ref())] {
                        if let Some(p) = p
                            && !p.is_absolute()
                        {
                            return Err(file_error(
                                file,
                                format!("{entry}: {field} {} is not absolute", p.display()),
                            ));
                        }
                    }
                    Kind::Oci(OciHandler {
                        path,
                        root: r.root,
                        args: r.args,
                    })
                }
                other => {
                    return Err(file_error(
                        file,
                        format!("{entry}: unknown kind {other:?}; use \"podbag\" or \"oci\""),
                    ));
                }
            };
            handlers.list.push(Handler { name: r.name, kind });
        }
        Ok(handlers)
    }

    /// The handlers in a file; each OCI runtime must exist and be executable.
    pub fn load(file: &Path) -> crate::Result<Handlers> {
        let text = std::fs::read_to_string(file).map_err(|e| {
            Error::new(
                ErrorKind::NotFound,
                format!("cannot read the runtime handlers in {}", file.display()),
                e.to_string(),
                "check the path given to --runtime-handlers",
            )
        })?;
        let handlers = Handlers::parse(&text, file)?;
        for h in &handlers.list {
            if let Kind::Oci(oci) = &h.kind {
                let runs = std::fs::metadata(&oci.path)
                    .map(|m| m.is_file() && executable(&m))
                    .map_err(|e| e.to_string());
                if runs != Ok(true) {
                    let why = runs
                        .err()
                        .unwrap_or_else(|| "not an executable file".into());
                    return Err(file_error(
                        file,
                        format!(
                            "handler {:?}: cannot run {}: {why}",
                            h.name,
                            oci.path.display()
                        ),
                    ));
                }
            }
        }
        Ok(handlers)
    }

    /// The handler with this name.
    pub fn find(&self, name: &str) -> crate::Result<&Handler> {
        self.list.iter().find(|h| h.name == name).ok_or_else(|| {
            let known: Vec<String> = self.list.iter().map(|h| format!("{:?}", h.name)).collect();
            Error::new(
                ErrorKind::InvalidInput,
                format!("no runtime handler {name:?}"),
                format!("podbag cri serve knows {}", known.join(", ")),
                "declare it in the file given to podbag cri serve --runtime-handlers, or use another RuntimeClass",
            )
        })
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Handler> {
        self.list.iter()
    }
}

#[cfg(unix)]
fn executable(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    m.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn executable(_: &std::fs::Metadata) -> bool {
    true
}

impl Handler {
    /// What the handler supports, for the CRI's Status. `userns`: this kernel runs pods
    /// with user namespaces (`pod::userns_supported`).
    pub fn features(&self, userns: bool) -> pb::RuntimeHandlerFeatures {
        match self.kind {
            Kind::Podbag => pb::RuntimeHandlerFeatures {
                // Read-only mounts are recursive unless asked otherwise (mount_setattr).
                recursive_read_only_mounts: true,
                user_namespaces: userns,
                ..Default::default()
            },
            // podbag passes neither `rro` nor user namespaces to the runtime.
            Kind::Oci(_) => pb::RuntimeHandlerFeatures::default(),
        }
    }

    /// The OCI runtime for container `id` under the kubelet's cgroup `parent`; None for
    /// podbag's own runtime. `root` defaults to `<runtime_dir>/oci/<name>`.
    pub fn oci_runtime(
        &self,
        runtime_dir: &Path,
        driver: CgroupDriver,
        parent: &str,
        id: &str,
    ) -> crate::Result<Option<OciRuntime>> {
        let Kind::Oci(oci) = &self.kind else {
            return Ok(None);
        };
        let (cgroups_path, systemd_cgroup) = mapping::oci_cgroups_path(driver, parent, id)?;
        let root = oci
            .root
            .clone()
            .unwrap_or_else(|| runtime_dir.join("oci").join(&self.name));
        Ok(Some(OciRuntime {
            handler: self.name.clone(),
            path: oci.path.display().to_string(),
            root: root.display().to_string(),
            args: oci.args.clone(),
            cgroups_path,
            systemd_cgroup,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_adds_handlers_after_the_default() {
        let h = Handlers::parse(
            r#"{"handlers": [
        {"name": "runc", "kind": "oci", "path": "/usr/sbin/runc", "args": ["--debug"]},
        {"name": "fast", "kind": "podbag"}]}"#,
            Path::new("h.json"),
        )
        .unwrap();
        let names: Vec<&str> = h.iter().map(|h| h.name.as_str()).collect();
        assert_eq!(names, ["", "runc", "fast"]);
        assert_eq!(
            h.find("runc").unwrap().kind,
            Kind::Oci(OciHandler {
                path: "/usr/sbin/runc".into(),
                root: None,
                args: vec!["--debug".into()]
            })
        );
        assert_eq!(h.find("").unwrap().kind, Kind::Podbag);
        let fast = h.find("fast").unwrap();
        assert!(fast.features(true).recursive_read_only_mounts);
        // podbag's own runtime has user namespaces where the kernel does.
        assert!(fast.features(true).user_namespaces);
        assert!(!fast.features(false).user_namespaces);
        let oci = h.find("runc").unwrap().features(true);
        assert!(!oci.recursive_read_only_mounts && !oci.user_namespaces);
    }

    #[test]
    fn an_unknown_handler_names_the_known_ones() {
        let e = Handlers::builtin().find("nope").unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput);
        assert!(
            e.to_string().contains(r#"no runtime handler "nope""#),
            "{e}"
        );
    }

    #[test]
    fn mistakes_in_the_file_are_refused() {
        for (text, part) in [
            (
                r#"{"handlers": [{"name": "a", "kind": "podbag"}, {"name": "a", "kind": "podbag"}]}"#,
                "twice",
            ),
            (
                r#"{"handlers": [{"name": "", "kind": "podbag"}]}"#,
                "DNS label",
            ),
            (
                r#"{"handlers": [{"name": "Big", "kind": "podbag"}]}"#,
                "DNS label",
            ),
            (r#"{"handlers": [{"name": "a", "kind": "kata"}]}"#, "kind"),
            (r#"{"handlers": [{"name": "a", "kind": "oci"}]}"#, "path"),
            (
                r#"{"handlers": [{"name": "a", "kind": "oci", "path": "runc"}]}"#,
                "absolute",
            ),
            (
                r#"{"handlers": [{"name": "a", "kind": "podbag", "path": "/x"}]}"#,
                "podbag",
            ),
            (
                r#"{"handlers": [{"name": "a", "kind": "podbag", "colour": 1}]}"#,
                "colour",
            ),
            ("not json", "h.json"),
        ] {
            let e = Handlers::parse(text, Path::new("h.json")).unwrap_err();
            assert_eq!(e.kind, ErrorKind::InvalidInput, "{text}");
            assert!(e.to_string().contains(part), "{text}: {e}");
        }
    }

    #[test]
    fn an_oci_handler_gives_the_runtime_with_its_default_root() {
        let h = Handlers::parse(
            r#"{"handlers": [{"name": "runc", "kind": "oci", "path": "/usr/sbin/runc"}, {"name": "p", "kind": "podbag"}]}"#,
            Path::new("h"),
        )
        .unwrap();
        let rt = h
            .find("runc")
            .unwrap()
            .oci_runtime(
                Path::new("/run/podbag"),
                CgroupDriver::Cgroupfs,
                "/kubepods/pod1",
                "c1",
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            (rt.handler.as_str(), rt.path.as_str(), rt.root.as_str()),
            ("runc", "/usr/sbin/runc", "/run/podbag/oci/runc")
        );
        assert_eq!(
            (rt.cgroups_path.as_str(), rt.systemd_cgroup),
            ("/kubepods/pod1/c1", false)
        );
        assert_eq!(
            h.find("p")
                .unwrap()
                .oci_runtime(Path::new("/r"), CgroupDriver::Cgroupfs, "", "c1")
                .unwrap(),
            None
        );
    }

    #[test]
    fn load_checks_that_the_runtime_can_run() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("h.json");
        std::fs::write(
            &file,
            r#"{"handlers": [{"name": "a", "kind": "oci", "path": "/nonexistent/runc"}]}"#,
        )
        .unwrap();
        assert!(
            Handlers::load(&file)
                .unwrap_err()
                .to_string()
                .contains("/nonexistent/runc")
        );
        assert_eq!(
            Handlers::load(&dir.path().join("none.json"))
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
    }
}

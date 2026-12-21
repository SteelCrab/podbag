use super::{Result, json};
use clap::{Subcommand, ValueEnum};
use podbag::dashboard::{
    cluster_migration::{self, Scope},
    kubernetes::{self, Resource},
    local_kubernetes::{self as local, LocalAction, Runtime},
};

#[derive(clap::Args)]
pub struct Args {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    #[value(alias = "pods")]
    Pod,
    #[value(alias = "services")]
    Service,
    #[value(alias = "deployments")]
    Deployment,
    #[value(alias = "pvc", alias = "claims", alias = "persistentvolumeclaim")]
    Claim,
    /// OpenShift only
    #[value(alias = "routes")]
    Route,
}

impl From<Kind> for Resource {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Pod => Self::Pods,
            Kind::Service => Self::Services,
            Kind::Deployment => Self::Deployments,
            Kind::Claim => Self::Claims,
            Kind::Route => Self::Routes,
        }
    }
}

#[derive(clap::Args)]
struct Selection {
    /// Kubeconfig context. Defaults to the current context
    #[arg(long)]
    context: Option<String>,
    /// Namespace. Defaults to the namespace of the selected context
    #[arg(short, long)]
    namespace: Option<String>,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum Engine {
    /// The Podbag-managed virtual machine on macOS
    #[cfg(target_os = "macos")]
    #[default]
    PodbagVm,
    /// The local engine selected by the Docker CLI
    #[cfg_attr(not(target_os = "macos"), default)]
    Current,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, ValueEnum)]
enum RuntimeArg {
    /// The node image's containerd
    #[default]
    Containerd,
    /// Experimental: `podbag cri serve` runs the pods. Needs the Podbag VM on macOS, or a
    /// rootful Podbag engine with PODBAG_KUBERNETES_NATIVE=1 and a static podbag on Linux.
    /// Each creation downloads the system images (about 560 MB)
    Podbag,
}

impl From<RuntimeArg> for Runtime {
    fn from(runtime: RuntimeArg) -> Self {
        match runtime {
            RuntimeArg::Containerd => Self::Containerd,
            RuntimeArg::Podbag => Self::Podbag,
        }
    }
}

#[derive(clap::Args)]
struct Owned {
    /// Only operate if the managed cluster still has this context
    #[arg(long)]
    context: Option<String>,
}

impl Owned {
    fn context(self) -> Result<String> {
        match self.context {
            Some(context) => Ok(context),
            None => Ok(local::saved()?
                .ok_or("Podbag has no local cluster to manage")?
                .context),
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the local Podbag cluster as JSON, or null if none exists
    Status,
    /// Create a local Kind cluster and print its status as JSON
    Create {
        /// Kubernetes release tag, for example v1.35.0. Defaults to Kind's version
        #[arg(long, visible_alias = "version")]
        kubernetes_version: Option<String>,
        /// Total number of nodes, including one control plane
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..))]
        nodes: u8,
        /// Engine for this cluster. The default on macOS is podbag-vm
        #[arg(long, value_enum, default_value_t = Engine::default())]
        engine: Engine,
        /// What runs the pods in the nodes. podbag is experimental
        #[arg(long, value_enum, default_value_t = RuntimeArg::default())]
        runtime: RuntimeArg,
    },
    /// Recreate the managed cluster with its saved settings, erasing workloads and data
    Reset(Owned),
    /// Delete the managed cluster, its workloads, data and private kubeconfig
    #[command(visible_alias = "remove")]
    Delete(Owned),
    /// List kubeconfig contexts as JSON
    Contexts,
    /// Count each resource type as JSON. Routes are counted only on OpenShift
    Counts {
        #[arg(long)]
        context: Option<String>,
        #[arg(short = 'A', long)]
        all_namespaces: bool,
    },
    /// List resources as JSON
    #[command(alias = "ls")]
    List {
        kind: Kind,
        #[command(flatten)]
        scope: Selection,
        #[arg(short = 'A', long, conflicts_with = "namespace")]
        all_namespaces: bool,
    },
    /// Print the JSON of one resource
    Inspect {
        kind: Kind,
        name: String,
        #[command(flatten)]
        scope: Selection,
    },
    /// Copy a resource to a different context and verify the destination
    Migrate {
        kind: Kind,
        name: String,
        /// Source kubeconfig context
        #[arg(long)]
        from: String,
        /// Destination kubeconfig context
        #[arg(long)]
        to: String,
        /// Source namespace. Defaults to the source context's namespace
        #[arg(long)]
        from_namespace: Option<String>,
        /// Destination namespace. Defaults to the destination context's namespace
        #[arg(long)]
        to_namespace: Option<String>,
        /// Require the source UID to match a previous inspection
        #[arg(long)]
        uid: Option<String>,
    },
}

pub fn run(args: Args) -> Result {
    match args.cmd {
        Cmd::Status => json(local::status()?),
        Cmd::Create {
            kubernetes_version,
            nodes,
            engine,
            runtime,
        } => json(local::change(LocalAction::Create {
            version: kubernetes_version,
            nodes,
            managed_vm: match engine {
                #[cfg(target_os = "macos")]
                Engine::PodbagVm => true,
                Engine::Current => false,
            },
            runtime: runtime.into(),
        })?),
        Cmd::Reset(owned) => json(local::change(LocalAction::Reset(owned.context()?))?),
        Cmd::Delete(owned) => json(local::change(LocalAction::Remove(owned.context()?))?),
        Cmd::Contexts => json(kubernetes::kube_contexts()?),
        Cmd::Counts {
            context,
            all_namespaces,
        } => json(kubernetes::kube_counts(context, all_namespaces)?),
        Cmd::List {
            kind,
            scope,
            all_namespaces,
        } => json(kubernetes::kube_list_in(
            kind.into(),
            all_namespaces,
            scope.context.as_deref(),
            scope.namespace.as_deref(),
        )?),
        Cmd::Inspect { kind, name, scope } => json(kubernetes::kube_inspect(
            kind.into(),
            &name,
            scope.context.as_deref(),
            scope.namespace.as_deref(),
        )?),
        Cmd::Migrate {
            kind,
            name,
            from,
            to,
            from_namespace,
            to_namespace,
            uid,
        } => {
            let (from, from_namespace) =
                kubernetes::kube_scope(Some(&from), from_namespace.as_deref())?;
            let (to, to_namespace) = kubernetes::kube_scope(Some(&to), to_namespace.as_deref())?;
            let resource = Resource::from(kind);
            cluster_migration::migrate(
                Scope {
                    context: &from,
                    namespace: &from_namespace,
                },
                Scope {
                    context: &to,
                    namespace: &to_namespace,
                },
                resource.key(),
                &name,
                uid.as_deref(),
                |phase| eprintln!("{phase}"),
            )?;
            json(serde_json::json!({
                "verified": true, "kind": resource.key(), "name": name,
                "context": to, "namespace": to_namespace
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    fn parse(args: &[&str]) -> Cmd {
        Cli::try_parse_from(std::iter::once("kube").chain(args.iter().copied()))
            .unwrap()
            .args
            .cmd
    }

    #[test]
    fn create_accepts_only_supported_node_counts_and_preserves_the_default_engine() {
        let Cmd::Create {
            kubernetes_version,
            nodes,
            engine,
            runtime,
        } = parse(&["create"])
        else {
            panic!()
        };
        assert_eq!(runtime, RuntimeArg::Containerd);
        assert_eq!(nodes, 1);
        assert_eq!(kubernetes_version, None);
        assert_eq!(
            matches!(engine, Engine::Current),
            !cfg!(target_os = "macos")
        );
        for count in ["0", "256", "-1"] {
            assert!(Cli::try_parse_from(["kube", "create", "--nodes", count]).is_err());
        }
        let Cmd::Create {
            nodes,
            kubernetes_version,
            engine: Engine::Current,
            ..
        } = parse(&[
            "create",
            "--nodes",
            "255",
            "--engine",
            "current",
            "--kubernetes-version",
            "v1.35.0",
        ])
        else {
            panic!()
        };
        assert_eq!(nodes, 255);
        assert_eq!(kubernetes_version.as_deref(), Some("v1.35.0"));
        let Cmd::Delete(owned) = parse(&["remove", "--context", "kind-example"]) else {
            panic!()
        };
        assert_eq!(owned.context.as_deref(), Some("kind-example"));
    }

    #[test]
    fn create_takes_the_pod_runtime() {
        let Cmd::Create { runtime, .. } = parse(&["create", "--runtime", "podbag"]) else {
            panic!()
        };
        assert_eq!(Runtime::from(runtime), Runtime::Podbag);
        let Cmd::Create { runtime, .. } = parse(&["create", "--runtime", "containerd"]) else {
            panic!()
        };
        assert_eq!(Runtime::from(runtime), Runtime::Containerd);
        assert!(Cli::try_parse_from(["kube", "create", "--runtime", "cri-o"]).is_err());
    }

    #[test]
    fn route_is_a_resource_kind() {
        for word in ["route", "routes"] {
            let Cmd::List { kind, .. } = parse(&["list", word]) else {
                panic!("not list");
            };
            assert_eq!(Resource::from(kind).key(), "routes");
        }
        let Cmd::Inspect { kind, name, scope } = parse(&["inspect", "route", "web", "-n", "shop"])
        else {
            panic!("not inspect");
        };
        assert_eq!(Resource::from(kind).key(), "routes");
        assert_eq!(
            (name.as_str(), scope.namespace.as_deref()),
            ("web", Some("shop"))
        );
        let Cmd::Migrate { kind, .. } =
            parse(&["migrate", "route", "web", "--from", "a", "--to", "b"])
        else {
            panic!("not migrate");
        };
        assert_eq!(Resource::from(kind).key(), "routes");
    }
}

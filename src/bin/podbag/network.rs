//! `network create|ls|rm|inspect`.

use crate::args::NetworkCmd;
use crate::image::report;
use podbag::network::{Network, docker_id_of};
use std::io::{self, Write};

pub fn run(cmd: NetworkCmd) -> i32 {
    #[cfg(target_os = "linux")]
    if let Ok(dirs) = podbag::paths::dirs()
        && podbag::swarm::peer::enrolled(&dirs)
    {
        let args = match &cmd {
            NetworkCmd::Ls => vec!["ls".to_owned()],
            NetworkCmd::Rm { names } => std::iter::once("rm".to_owned())
                .chain(names.iter().cloned())
                .collect(),
            NetworkCmd::Inspect { name } => vec!["inspect".to_owned(), name.clone()],
            _ => Vec::new(),
        };
        if !args.is_empty() {
            return podbag::swarm::peer::command(&dirs, "network", &args, true)
                .map_or_else(|e| report(&e), |()| 0);
        }
    }
    match cmd {
        NetworkCmd::Create {
            subnet,
            ipv6,
            subnet6,
            labels,
            name,
        } => match podbag::network::parse_labels(&labels).and_then(|labels| {
            if ipv6 || subnet6.is_some() {
                Network::create_dual_stack(&name, subnet.as_deref(), subnet6, labels)
            } else {
                Network::create_with(&name, subnet.as_deref(), labels)
            }
        }) {
            Ok(n) => {
                println!("{}", n.id);
                0
            }
            Err(e) => report(&e),
        },
        NetworkCmd::Ls => match Network::list() {
            Ok(list) => {
                let mut rows: Vec<[String; 4]> = list
                    .iter()
                    .map(|n| {
                        [
                            n.id.clone(),
                            n.name.clone(),
                            "bridge".into(),
                            "local".into(),
                        ]
                    })
                    .collect();
                // The two modes Docker also lists as networks.
                for (name, driver) in [("host", "host"), ("none", "null")] {
                    let id = docker_id_of(name);
                    rows.push([id[..12].into(), name.into(), driver.into(), "local".into()]);
                }
                rows.sort_by(|a, b| a[1].cmp(&b[1]));
                println!("{:<15}{:<20}{:<10}SCOPE", "NETWORK ID", "NAME", "DRIVER");
                for [id, name, driver, scope] in rows {
                    println!("{id:<15}{name:<20}{driver:<10}{scope}");
                }
                0
            }
            Err(e) => report(&e),
        },
        NetworkCmd::Rm { names } => {
            let mut code = 0;
            for name in names {
                match Network::remove(&name) {
                    Ok(()) => println!("{name}"),
                    Err(e) => code = report(&e),
                }
            }
            code
        }
        #[cfg(unix)]
        NetworkCmd::Connect {
            aliases,
            ip,
            ip6,
            network,
            container,
        } => match podbag::ContainerHandle::get(&container).and_then(|h| {
            h.connect_with_addresses(
                &network,
                &aliases,
                podbag::network::FixedAddresses {
                    ipv4: ip,
                    ipv6: ip6,
                },
            )
        }) {
            Ok(()) => 0,
            Err(e) => report(&e),
        },
        #[cfg(unix)]
        NetworkCmd::Disconnect { network, container } => {
            match podbag::ContainerHandle::get(&container).and_then(|h| h.disconnect(&network)) {
                Ok(()) => 0,
                Err(e) => report(&e),
            }
        }
        // Containers need Linux.
        #[cfg(not(unix))]
        NetworkCmd::Connect { .. } | NetworkCmd::Disconnect { .. } => crate::unsupported(),
        // The Windows CLI forwards these requests to its Linux engine.
        #[cfg(unix)]
        NetworkCmd::Inspect { name } if matches!(name.as_str(), "host" | "none") => {
            print_network(&podbag::api::objects::special_network_json(&name))
        }
        NetworkCmd::Inspect { name } => match Network::get(&name) {
            Ok(n) => print_network(&n),
            Err(e) => report(&e),
        },
    }
}

fn print_network(network: &impl serde::Serialize) -> i32 {
    let mut stdout = io::stdout().lock();
    let result = serde_json::to_writer_pretty(&mut stdout, network)
        .and_then(|()| writeln!(stdout).map_err(serde_json::Error::io));
    match result {
        Ok(()) => 0,
        Err(e) if e.io_error_kind() == Some(io::ErrorKind::BrokenPipe) => 0,
        Err(e) => report(&podbag::Error::new(
            podbag::ErrorKind::Runtime,
            "cannot write the network details",
            e.to_string(),
            "check stdout",
        )),
    }
}

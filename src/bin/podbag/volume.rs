//! `volume create|ls|rm|inspect`.

use crate::args::VolumeCmd;
use crate::image::report;
use podbag::api::router::label_matches;
use podbag::{Error, ErrorKind, Volume};

pub fn run(cmd: VolumeCmd) -> i32 {
    match cmd {
        VolumeCmd::Create {
            labels,
            options,
            driver,
            name,
        } => match create(name.as_deref(), &labels, &driver, &options) {
            Ok(v) => {
                println!("{}", v.name);
                0
            }
            Err(e) => report(&e),
        },
        VolumeCmd::Ls { quiet, filters } => {
            match Volume::list().and_then(|list| select_by_label(list, &filters)) {
                Ok(list) => {
                    if !quiet {
                        println!("{:<10}VOLUME NAME", "DRIVER");
                    }
                    for v in list {
                        if quiet {
                            println!("{}", v.name);
                        } else {
                            println!("{:<10}{}", v.driver(), v.name);
                        }
                    }
                    0
                }
                Err(e) => report(&e),
            }
        }
        VolumeCmd::Rm { force, names } => {
            let mut code = 0;
            for name in names {
                match Volume::remove(&name, force) {
                    Ok(()) => println!("{name}"),
                    Err(e) => code = report(&e),
                }
            }
            code
        }
        VolumeCmd::Inspect { name } => match Volume::get(&name) {
            Ok(v) => {
                println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                0
            }
            Err(e) => report(&e),
        },
    }
}

/// Keep the volumes that match every `label=KEY` or `label=KEY=VALUE` filter.
fn select_by_label(list: Vec<Volume>, filters: &[String]) -> podbag::Result<Vec<Volume>> {
    let wants = filters
        .iter()
        .map(|filter| {
            let want = filter
                .strip_prefix("label=")
                .filter(|w| !w.split_once('=').map_or(*w, |(key, _)| key).is_empty());
            want.ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidInput,
                    format!("invalid filter {filter:?}"),
                    "only label filters are supported",
                    "write it as label=KEY or label=KEY=VALUE",
                )
            })
        })
        .collect::<podbag::Result<Vec<_>>>()?;
    Ok(list
        .into_iter()
        .filter(|v| wants.iter().all(|w| label_matches(w, &v.labels)))
        .collect())
}

fn create(
    name: Option<&str>,
    labels: &[String],
    driver: &str,
    options: &[String],
) -> podbag::Result<Volume> {
    let labels = podbag::network::parse_labels(labels)?;
    let opts = podbag::network::parse_labels(options)?;
    Volume::create_with_driver(&podbag::paths::dirs()?, name, labels, driver, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn volume(name: &str, labels: &[(&str, &str)]) -> Volume {
        Volume {
            name: name.to_string(),
            mountpoint: String::new(),
            created: 0,
            anonymous: false,
            labels: labels
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            nfs: None,
            plugin: None,
        }
    }

    fn names(list: &[Volume]) -> Vec<&str> {
        list.iter().map(|v| v.name.as_str()).collect()
    }

    #[test]
    fn ls_filters_by_label_key_or_exact_value() {
        let all = vec![
            volume("qa", &[("team", "qa")]),
            volume("dev", &[("team", "dev")]),
            volume("plain", &[]),
        ];
        let pick = |filters: &[&str]| {
            let filters: Vec<String> = filters.iter().map(|f| f.to_string()).collect();
            select_by_label(all.clone(), &filters).unwrap()
        };
        assert_eq!(names(&pick(&[])), ["qa", "dev", "plain"]);
        assert_eq!(names(&pick(&["label=team"])), ["qa", "dev"]);
        assert_eq!(names(&pick(&["label=team=qa"])), ["qa"]);
        assert!(names(&pick(&["label=team=ops"])).is_empty());
        assert!(names(&pick(&["label=team=qa", "label=env"])).is_empty());
        assert!(select_by_label(all.clone(), &["team=qa".to_string()]).is_err());
        assert!(select_by_label(all, &["label==qa".to_string()]).is_err());
    }

    #[test]
    fn ls_parses_repeated_filter_and_quiet_flags() {
        let cli = crate::args::Cli::try_parse_from([
            "podbag",
            "volume",
            "ls",
            "-q",
            "--filter",
            "label=team=qa",
            "--filter=label=env",
        ])
        .unwrap();
        let crate::args::Cmd::Volume { cmd } = cli.cmd else {
            panic!("expected the volume command");
        };
        let VolumeCmd::Ls { quiet, filters } = cmd else {
            panic!("expected volume ls");
        };
        assert!(quiet);
        assert_eq!(filters, ["label=team=qa", "label=env"]);
    }
}

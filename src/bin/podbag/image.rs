//! `pull`, `images`, `load`, `save`, `rmi` and `system`.

use crate::args::{ConfigCmd, HistoryFormat, SystemCmd};
use podbag::config::{self, ImageCompression};
use podbag::image::human_size;
use podbag::{Error, ErrorKind, Image};

/// Print an error the CLI way and return its exit code.
pub fn report(e: &Error) -> i32 {
    eprintln!("podbag: {e}");
    e.exit_code()
}

pub fn load(input: Option<&std::path::Path>, quiet: bool) -> i32 {
    let loaded = match input {
        Some(path) => match std::fs::File::open(path) {
            Ok(mut f) => Image::load(&mut f),
            Err(e) => Err(Error::io(
                format!("cannot open {}", path.display()),
                &e,
                "check the path",
            )),
        },
        None => Image::load(&mut std::io::stdin().lock()),
    };
    match loaded {
        Ok(report) => {
            if !quiet {
                for name in &report.names {
                    println!("Loaded image: {name}");
                }
                for id in &report.untagged {
                    println!("Loaded image ID: {id}");
                }
            }
            0
        }
        Err(e) => report(&e),
    }
}

#[cfg(unix)]
pub fn import(source: &str, options: podbag::image::ImportOptions) -> i32 {
    let imported = match source {
        "-" => Image::import(&mut std::io::stdin().lock(), options),
        url if podbag::image::archive_url(url) => Image::import_url(url, options),
        path => std::fs::File::open(path)
            .map_err(|e| Error::io(format!("cannot open {path}"), &e, "check the path"))
            .and_then(|mut file| Image::import(&mut file, options)),
    };
    match imported {
        Ok(id) => {
            println!("{id}");
            0
        }
        Err(e) => report(&e),
    }
}

/// Write the history as JSON on stdout. A closed pipe passes the way it does
/// for the tables; any other write failure is reported like one.
fn print_json<W: std::io::Write>(
    out: &mut W,
    history: &[podbag::image::HistoryItem],
) -> podbag::Result<()> {
    let write = |out: &mut W| -> serde_json::Result<()> {
        serde_json::to_writer(&mut *out, history)?;
        out.write_all(b"\n").map_err(serde_json::Error::io)
    };
    match write(out) {
        Ok(()) => Ok(()),
        Err(err) if err.io_error_kind() == Some(std::io::ErrorKind::BrokenPipe) => Ok(()),
        Err(err) => Err(Error::new(
            ErrorKind::Runtime,
            "cannot write the image history",
            err.to_string(),
            "check stdout",
        )),
    }
}

#[cfg(unix)]
pub fn history(name: &str, no_trunc: bool, format: HistoryFormat) -> i32 {
    match Image::history(name) {
        Ok(history) => {
            if format == HistoryFormat::Json {
                return print_json(&mut std::io::stdout().lock(), &history)
                    .map_or_else(|e| report(&e), |()| 0);
            }
            let rows = history
                .into_iter()
                .map(|row| {
                    let id = if no_trunc || row.id == "<missing>" {
                        row.id
                    } else {
                        short_digest(&row.id)
                    };
                    let created = if row.created > 0 {
                        podbag::shim::logbook::rfc3339(row.created as u64, 0)
                    } else {
                        "-".to_string()
                    };
                    let command = if no_trunc || row.created_by.chars().count() <= 45 {
                        row.created_by
                    } else {
                        format!("{}…", row.created_by.chars().take(44).collect::<String>())
                    };
                    [id, created, command, human_size(row.size), row.comment]
                })
                .collect::<Vec<_>>();
            print_table(
                &["IMAGE", "CREATED", "CREATED BY", "SIZE", "COMMENT"],
                &rows,
            )
            .map_or_else(|e| report(&e), |()| 0)
        }
        Err(e) => report(&e),
    }
}

pub fn save(output: Option<&std::path::Path>, names: &[String]) -> i32 {
    use std::io::IsTerminal;
    let saved = match output {
        Some(path) => std::fs::File::create(path)
            .map_err(|e| {
                Error::io(
                    format!("cannot create {}", path.display()),
                    &e,
                    "check the path",
                )
            })
            .and_then(|mut f| Image::save(names, &mut f)),
        None if std::io::stdout().is_terminal() => Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot save images to a terminal",
            "the archive is binary",
            "redirect stdout to a file, or use -o FILE",
        )),
        None => Image::save(names, &mut std::io::stdout().lock()),
    };
    match saved {
        Ok(()) => 0,
        Err(e) => report(&e),
    }
}

pub fn pull(name: &str) -> i32 {
    match Image::pull_with_progress(name) {
        Ok(image) => {
            println!("{}@{}", image.name, image.digest);
            0
        }
        Err(e) => report(&e),
    }
}

pub fn check_image(name: &str) -> i32 {
    let report = match Image::check(name) {
        Ok(r) => r,
        Err(e) => return report(&e),
    };
    let libc = match report.image_libc.as_slice() {
        [] => "no C library".to_string(),
        list => list
            .iter()
            .map(|l| l.name())
            .collect::<Vec<_>>()
            .join(" and "),
    };
    println!(
        "{name}: {} programs and libraries checked; the image has {libc}",
        report.files_checked
    );
    for f in &report.findings {
        let level = if f.is_error() { "error" } else { "warning" };
        println!("{level}: {} {}", f.path, f.text());
        println!("  fix: {}", f.fix);
    }
    if report.findings.is_empty() {
        println!("no problems found");
    }
    i32::from(report.has_problems())
}

pub fn images() -> i32 {
    match Image::list() {
        Ok(list) => {
            let rows: Vec<[String; 3]> = list
                .iter()
                .map(|i| [i.name.clone(), short_digest(&i.digest), human_size(i.size)])
                .collect();
            print_table(&["NAME", "DIGEST", "SIZE"], &rows).map_or_else(|e| report(&e), |()| 0)
        }
        Err(e) => report(&e),
    }
}

pub fn rmi(names: &[String]) -> i32 {
    let mut code = 0;
    for name in names {
        match Image::remove(name) {
            Ok(removed) => removed.iter().for_each(|n| println!("Untagged: {n}")),
            Err(e) => code = report(&e),
        }
    }
    code
}

fn engine_config(cmd: ConfigCmd) -> podbag::Result<()> {
    let invalid = |why: String| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot read engine configuration input",
            why,
            "send the original and edited text in the expected format",
        )
    };
    let dirs = podbag::paths::dirs()?;
    let document = match cmd {
        ConfigCmd::Show => config::document(&dirs)?,
        ConfigCmd::Check => {
            let text = std::io::read_to_string(std::io::stdin().lock())
                .map_err(|e| invalid(e.to_string()))?;
            config::parse(&text)?;
            return Ok(());
        }
        ConfigCmd::Apply => {
            let edit = serde_json::from_reader(std::io::stdin().lock())
                .map_err(|e| invalid(e.to_string()))?;
            config::apply_edit(&dirs, edit)?
        }
    };
    serde_json::to_writer(std::io::stdout().lock(), &document).map_err(|e| {
        Error::new(
            ErrorKind::Runtime,
            "cannot write engine configuration output",
            e.to_string(),
            "check stdout",
        )
    })?;
    println!();
    Ok(())
}

pub fn system(cmd: SystemCmd) -> i32 {
    match cmd {
        SystemCmd::Config { cmd } => match engine_config(cmd) {
            Ok(()) => 0,
            Err(e) => report(&e),
        },
        SystemCmd::Df => match podbag::disk_usage() {
            Ok(u) => {
                let rows = [
                    ["Images".to_string(), u.images.to_string(), "-".to_string()],
                    [
                        "Objects".to_string(),
                        u.objects.to_string(),
                        human_size(u.object_bytes),
                    ],
                    [
                        "Compressed".to_string(),
                        u.compressed_objects.to_string(),
                        format!(
                            "{} ({} before)",
                            human_size(u.compressed_bytes),
                            human_size(u.original_bytes)
                        ),
                    ],
                    [
                        "Containers".to_string(),
                        u.containers.to_string(),
                        "-".to_string(),
                    ],
                    [
                        "Checkpoints".to_string(),
                        u.checkpoints.to_string(),
                        human_size(u.checkpoint_bytes),
                    ],
                ];
                print_table(&["TYPE", "COUNT", "SIZE"], &rows).map_or_else(|e| report(&e), |()| 0)
            }
            Err(e) => report(&e),
        },
        // Handled in main on Unix; there is no service elsewhere.
        SystemCmd::Docker { cmd } => crate::dockerctx::run(cmd),
        SystemCmd::Service { .. } | SystemCmd::DialStdio { .. } => report(&Error::new(
            ErrorKind::Unsupported,
            "cannot serve the Docker API on this operating system",
            "the service needs Unix sockets and Linux containers",
            "run podbag on Linux",
        )),
        SystemCmd::Prune { force: false } => report(&Error::new(
            ErrorKind::InvalidInput,
            "refusing to prune without confirmation",
            "prune deletes every image that no container uses",
            "add -f to confirm",
        )),
        SystemCmd::Verify { fix } => match podbag::verify_store(fix) {
            Ok(r) => {
                println!("Checked {} files: {} damaged", r.objects, r.damaged.len());
                if !r.images.is_empty() {
                    println!("Images that use them: {}", r.images.join(", "));
                }
                if !r.removed.is_empty() {
                    println!(
                        "Removed: {} (pull or load them again)",
                        r.removed.join(", ")
                    );
                }
                if !r.in_use.is_empty() {
                    println!(
                        "Kept, a container uses them: {} (remove the containers, then run this again)",
                        r.in_use.join(", ")
                    );
                }
                if !fix && !r.damaged.is_empty() {
                    println!("Run `podbag system verify --fix` to remove them");
                }
                let healthy = r.damaged.is_empty() || (fix && r.in_use.is_empty());
                i32::from(!healthy)
            }
            Err(e) => report(&e),
        },
        SystemCmd::Compress { images } => match podbag::image::compress_images(&images) {
            Ok(r) => {
                for name in &r.skipped {
                    eprintln!("podbag: {name} is not compressed: a container uses it");
                }
                println!(
                    "Compressed {} images: {} \u{2192} {}",
                    r.report.images,
                    human_size(r.report.bytes_before),
                    human_size(r.report.bytes_after)
                );
                0
            }
            Err(e) => report(&e),
        },
        SystemCmd::Decompress { images } => match podbag::image::decompress_images(&images) {
            Ok(n) => {
                println!("Decompressed {n} images");
                0
            }
            Err(e) => report(&e),
        },
        SystemCmd::RegistryProxy { set } => {
            use podbag::image::proxy;
            let result = podbag::paths::dirs().and_then(|dirs| {
                if set {
                    let settings = proxy::read_json(std::io::stdin().lock())?;
                    proxy::save(&dirs, settings)
                } else {
                    proxy::load(&dirs)
                }
            });
            match result {
                Ok(settings) => {
                    // No credentials or inherited environment values are returned.
                    println!("{}", serde_json::to_string(&settings).unwrap());
                    0
                }
                Err(error) => report(&error),
            }
        }
        SystemCmd::Compression { mode, after, json } => {
            match compression(mode.as_deref(), after.as_deref()) {
                Ok(c) if json => {
                    println!(
                        "{{\"mode\":\"{}\",\"after\":{}}}",
                        c.image_compression.name(),
                        c.compress_idle_after
                    );
                    0
                }
                Ok(c) => {
                    match c.image_compression {
                        ImageCompression::Off => println!("Image compression: off"),
                        ImageCompression::Idle => println!(
                            "Image compression: idle (images unused for {})",
                            config::format_age(c.compress_idle_after)
                        ),
                    }
                    0
                }
                Err(e) => report(&e),
            }
        }
        SystemCmd::NetworkSettings {
            set,
            expect_revision,
        } => match network_settings(set.as_deref(), expect_revision.as_deref()) {
            Ok(settings) => {
                println!("{}", serde_json::json!(settings));
                0
            }
            Err(e) => report(&e),
        },
        SystemCmd::Prune { force: true } => match podbag::prune() {
            Ok(r) => {
                println!(
                    "Deleted {} images, reclaimed {}",
                    r.removed_images.len() + r.removed_ids.len(),
                    human_size(r.freed_bytes)
                );
                0
            }
            Err(e) => report(&e),
        },
    }
}

fn network_settings(
    set: Option<&str>,
    expected_revision: Option<&str>,
) -> podbag::Result<podbag::network::NetworkSettings> {
    let dirs = podbag::paths::dirs()?;
    let Some(set) = set else {
        return podbag::network::settings(&dirs);
    };
    let requested = serde_json::from_str(set).map_err(|error| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot read the requested network settings",
            error.to_string(),
            "pass the network preferences as a JSON object",
        )
    })?;
    podbag::network::save_settings(&dirs, requested, expected_revision)
}

/// Save what `system compression` was given, then the settings in effect (environment
/// overrides included). The age goes first: the mode is already checked by clap, so a bad
/// age saves nothing.
fn compression(mode: Option<&str>, after: Option<&str>) -> podbag::Result<config::Config> {
    let dirs = podbag::paths::dirs()?;
    for (key, value) in [("compress_idle_after", after), ("image_compression", mode)] {
        if let Some(value) = value {
            config::set_value(&dirs, key, value)?;
        }
    }
    config::load(&dirs)
}

fn short_digest(d: &str) -> String {
    d.strip_prefix("sha256:")
        .unwrap_or(d)
        .chars()
        .take(12)
        .collect()
}

/// The image tables: cells separated by two spaces.
pub fn print_table<const N: usize>(header: &[&str; N], rows: &[[String; N]]) -> podbag::Result<()> {
    crate::table::print_table(header, rows, "  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use podbag::image::HistoryItem;

    fn row(id: &str, created_by: &str, size: u64) -> HistoryItem {
        HistoryItem {
            id: id.to_string(),
            created: 0,
            created_by: created_by.to_string(),
            tags: vec!["local/long:1".to_string()],
            size,
            comment: "layer".to_string(),
        }
    }

    /// The JSON document `print_json` writes, parsed back.
    fn json(rows: &[HistoryItem]) -> serde_json::Value {
        let mut out = Vec::new();
        print_json(&mut out, rows).expect("writing to a Vec cannot fail");
        let text = String::from_utf8(out).expect("the history is UTF-8");
        assert!(text.ends_with('\n'), "one document, one line: {text:?}");
        serde_json::from_str(&text).unwrap()
    }

    /// A writer that always fails the way the given kind says.
    struct Failing(std::io::ErrorKind);

    impl std::io::Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(self.0))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn print_json_keeps_the_store_order() {
        let rows = vec![
            row("sha256:newest", "RUN make", 20),
            row("sha256:oldest", "ADD . /app", 10),
        ];
        let parsed = json(&rows);
        let ids: Vec<&str> = parsed
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["Id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["sha256:newest", "sha256:oldest"]);
    }

    #[test]
    fn print_json_leaves_long_commands_and_sizes_alone() {
        let long = "RUN apt-get update && apt-get install -y --no-install-recommends \
                    build-essential curl git ca-certificates python3 python3-pip";
        assert!(long.chars().count() > 45);
        let rows = vec![row("sha256:abcdef0123456789", long, 123_456_789)];
        let parsed = json(&rows);
        assert_eq!(parsed[0]["CreatedBy"], long);
        assert_eq!(parsed[0]["Size"], 123_456_789);
        assert_eq!(parsed[0]["Id"], "sha256:abcdef0123456789");
    }

    #[test]
    fn print_json_reports_a_failed_write_but_allows_a_closed_pipe() {
        let rows = [row("sha256:one", "RUN make", 10)];
        let mut full = Failing(std::io::ErrorKind::Other);
        let err = print_json(&mut full, &rows).expect_err("a failed write is an error");
        assert!(
            err.to_string().contains("cannot write the image history"),
            "{err}"
        );
        let mut closed = Failing(std::io::ErrorKind::BrokenPipe);
        assert!(print_json(&mut closed, &rows).is_ok());
    }
}

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_podbag");

#[test]
fn run_and_create_report_a_missing_env_file_before_creating_a_container()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let env_file = dir.path().join("missing settings.env");
    for command in ["run", "create"] {
        let out = Command::new(BIN)
            .args([command, "--env-file"])
            .arg(&env_file)
            .args(["--rootfs", "unavailable-rootfs", "/bin/true"])
            .output()?;
        assert_eq!(out.status.code(), Some(125));
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("cannot read environment file"), "{stderr}");
        assert!(
            stderr.contains(env_file.to_str().ok_or("non-UTF-8 test path")?),
            "{stderr}"
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn the_wsl_keepalive_waits_for_its_host_connection() {
    use std::io::Read;
    use std::process::Stdio;

    let mut child = Command::new(BIN)
        .arg(podbag::wsl::KEEPALIVE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut ready)
        .unwrap();
    assert_eq!(ready, [podbag::wsl::OBSERVER_READY]);
    assert!(child.try_wait().unwrap().is_none());
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[test]
fn shell_completions_follow_the_public_cli_without_an_engine() {
    for shell in [
        "bash",
        "zsh",
        "fish",
        "powershell",
        "elvish",
        "nushell",
        "carapace",
    ] {
        let out = Command::new(BIN)
            .args(["completions", shell])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let script = String::from_utf8(out.stdout).unwrap();
        for word in ["volume", "create", "password-stdin"] {
            assert!(script.contains(word), "{shell}: missing {word}");
        }
        for hidden in ["__keeper", "__install-self", "desktop-view"] {
            assert!(!script.contains(hidden), "{shell}: exposed {hidden}");
        }
    }
    let out = Command::new(BIN)
        .args(["completions", "no-such-shell"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn images_reports_output_failures_but_allows_closed_pipes() -> std::io::Result<()> {
    use std::fs::OpenOptions;

    let tmp = tempfile::tempdir()?;
    let images = || {
        let mut command = Command::new(BIN);
        command
            .arg("images")
            .env("PODBAG_DATA_DIR", tmp.path().join("data"))
            .env("PODBAG_RUNTIME_DIR", tmp.path().join("run"))
            .env("PODBAG_CONFIG_DIR", tmp.path().join("config"));
        command
    };

    let full = OpenOptions::new().write(true).open("/dev/full")?;
    let out = images().stdout(full).output()?;
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(125), "{error}");
    assert!(error.contains("cannot write the table"), "{error}");

    // With stderr unwritable as well there is nowhere to print the error, but the exit
    // status still reports it instead of a panic (101).
    let full = OpenOptions::new().write(true).open("/dev/full")?;
    let out = images().stdout(full.try_clone()?).stderr(full).output()?;
    assert_eq!(out.status.code(), Some(125));

    let (reader, writer) = std::io::pipe()?;
    drop(reader);
    let out = images().stdout(writer).output()?;
    assert!(out.status.success(), "{:?}", out.stderr);
    assert!(out.stderr.is_empty(), "{:?}", out.stderr);
    Ok(())
}

#[test]
fn short_shell_names_generate_the_same_completions_as_the_full_names() {
    let completions = |shell: &str| {
        Command::new(BIN)
            .args(["completions", shell])
            .output()
            .unwrap()
    };
    for (short, full) in [("nu", "nushell"), ("pwsh", "powershell")] {
        let short_out = completions(short);
        assert!(
            short_out.status.success(),
            "{short}: {}",
            String::from_utf8_lossy(&short_out.stderr)
        );
        let full_out = completions(full);
        assert!(
            full_out.status.success(),
            "{full}: {}",
            String::from_utf8_lossy(&full_out.stderr)
        );
        assert_eq!(short_out.stdout, full_out.stdout, "{short} != {full}");
    }
}

#[test]
fn version_prints_package_version() {
    let out = Command::new(BIN).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("podbag {}", env!("CARGO_PKG_VERSION"))
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn help_lists_both_compose_providers() -> std::io::Result<()> {
    let out = Command::new(BIN).arg("--help").output()?;
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Run Docker Compose against Podbag"));

    let out = Command::new(BIN).args(["help", "compose"]).output()?;
    assert!(out.status.success());
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(help.contains("PODBAG_COMPOSE_PROVIDER=native"), "{help}");
    assert!(help.contains("Docker Compose plugin"), "{help}");
    Ok(())
}

#[test]
fn info_help_lists_the_json_option() {
    let out = Command::new(BIN).args(["info", "--help"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("--json"));
}

#[cfg(target_os = "linux")]
#[test]
fn info_reports_local_state_without_an_api_service() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let run = |args: &[&str]| {
        Command::new(BIN)
            .arg("info")
            .args(args)
            .env("PODBAG_DATA_DIR", &data)
            .env("PODBAG_RUNTIME_DIR", tmp.path().join("run"))
            .env("PODBAG_CONFIG_DIR", tmp.path().join("config"))
            .output()
            .unwrap()
    };
    let out = run(&["--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let info: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(info["ServerVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["DockerRootDir"], data.to_str().unwrap());
    assert_eq!(info["OSType"], "linux");
    for key in [
        "Containers",
        "ContainersRunning",
        "ContainersPaused",
        "ContainersStopped",
        "Images",
    ] {
        assert_eq!(info[key], 0, "{key}");
    }

    let out = run(&[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    for expected in [
        "Containers: 0",
        "  Running: 0",
        "  Paused: 0",
        "  Stopped: 0",
        "Images: 0",
    ] {
        assert!(text.lines().any(|line| line == expected), "{text}");
    }
    assert!(
        text.lines()
            .any(|line| line == format!("Data Directory: {}", data.display()))
    );

    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("containers"), []).unwrap();
    let out = run(&["--json"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot list containers"));
}

#[test]
fn unknown_argument_exits_2() {
    let out = Command::new(BIN).arg("no-such-command").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

// On macOS the command runs in the VM (tests/macos_vm.rs covers the forwarding).
#[cfg(not(target_os = "macos"))]
#[test]
fn prune_requires_force() {
    let out = Command::new(BIN)
        .args(["system", "prune"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("add -f to confirm"), "{err}");
}

#[test]
fn image_history_json_is_advertised_and_unknown_formats_are_refused() -> std::io::Result<()> {
    let help = Command::new(BIN)
        .args(["image", "history", "--help"])
        .output()?;
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("--format <FORMAT>"), "{text}");
    assert!(text.contains("json"), "{text}");

    let out = Command::new(BIN)
        .args(["image", "history", "--format", "yaml", "nginx"])
        .output()?;
    assert_eq!(out.status.code(), Some(2));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("possible values: table, json"), "{err}");
    assert!(out.stdout.is_empty());
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn image_history_json_reports_a_missing_image_without_printing_anything() -> std::io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let out = Command::new(BIN)
        .args(["image", "history", "--format", "json", "no-such-image"])
        .env("PODBAG_DATA_DIR", tmp.path().join("data"))
        .env("PODBAG_RUNTIME_DIR", tmp.path().join("run"))
        .env("PODBAG_CONFIG_DIR", tmp.path().join("config"))
        .output()?;
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(125), "{err}");
    assert!(err.starts_with("podbag: "), "{err}");
    assert!(
        out.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    Ok(())
}

#[test]
fn image_commands_exist() {
    for args in [
        &["pull", "--help"][..],
        &["images", "--help"],
        &["rmi", "--help"],
        &["system", "df", "--help"],
    ] {
        let out = Command::new(BIN).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn dashboard_commands_are_visible_and_print_help_without_an_engine() {
    let commands = ["engine", "import", "kube", "settings", "tutorial"];
    let help = Command::new(BIN).arg("--help").output().unwrap();
    let help = String::from_utf8_lossy(&help.stdout);
    for command in commands {
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some(command))
        );
    }
    for args in [
        ["engine", "prune", "--help"],
        ["import", "images", "--help"],
        ["kube", "migrate", "--help"],
        ["settings", "startup", "--help"],
        ["tutorial", "session", "--help"],
    ] {
        let out = Command::new(BIN).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    #[cfg(any(target_os = "macos", windows))]
    {
        assert!(
            help.lines()
                .any(|line| line.split_whitespace().next() == Some("vm"))
        );
        assert!(
            Command::new(BIN)
                .args(["vm", "--help"])
                .output()
                .unwrap()
                .status
                .success()
        );
    }
}

// podbag as the first process of a PID namespace (a container's entry point, or
// `unshare -pf`) is a CLI like any other: only the macOS VM's /init is an init.
//
// It runs in a sandbox, so a regression cannot reach this machine: a root of its own
// (the binary and its libraries), new mount, UTS, IPC and network namespaces, and a
// KILL for the whole PID namespace when the time is up.
#[cfg(target_os = "linux")]
#[test]
fn pid_one_runs_the_cli() {
    if Command::new("sudo")
        .args(["-n", "true"])
        .status()
        .map_or(true, |s| !s.success())
    {
        eprintln!("no sudo: skipped");
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let place = |from: &std::path::Path, to: &std::path::Path| {
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::copy(from, to).unwrap();
    };
    place(std::path::Path::new(BIN), &root.path().join("podbag"));
    let ldd = Command::new("ldd").arg(BIN).output().unwrap();
    for lib in String::from_utf8_lossy(&ldd.stdout)
        .split_whitespace()
        .filter(|w| w.starts_with('/'))
    {
        let lib = std::path::Path::new(lib);
        place(lib, &root.path().join(lib.strip_prefix("/").unwrap()));
    }
    let out = Command::new("sudo")
        .args([
            "-n", "timeout", "-s", "KILL", "20", "unshare", "--pid", "--fork",
        ])
        .args([
            "--kill-child",
            "--mount",
            "--uts",
            "--ipc",
            "--net",
            "--root",
        ])
        .arg(root.path())
        .args(["/podbag", "--version"])
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("podbag"));
}

// On macOS and Windows the command runs where the engine runs (the VM, WSL).
#[cfg(target_os = "linux")]
#[test]
fn system_compression_saves_the_mode_and_shows_it() {
    let config = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(BIN)
            .arg("system")
            .arg("compression")
            .args(args)
            .env("PODBAG_CONFIG_DIR", config.path())
            .env_remove("PODBAG_IMAGE_COMPRESSION")
            .env_remove("PODBAG_COMPRESS_IDLE_AFTER")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let saved = r#"{"mode":"idle","after":172800}"#;
    assert_eq!(run(&["idle", "--after", "2d", "--json"]), saved);
    assert_eq!(run(&["--json"]), saved);
    assert_eq!(run(&["off"]), "Image compression: off");
    let text = std::fs::read_to_string(config.path().join("config.toml")).unwrap();
    assert_eq!(
        text,
        "compress_idle_after = \"2d\"\nimage_compression = \"off\"\n"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn system_network_settings_enforces_an_optional_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::new(BIN)
            .args(["system", "network-settings"])
            .args(args)
            .env("PODBAG_CONFIG_DIR", tmp.path().join("config"))
            .env("PODBAG_DATA_DIR", tmp.path().join("data"))
            .env("PODBAG_RUNTIME_DIR", tmp.path().join("run"))
            .env_remove("PODBAG_DEFAULT_SUBNET")
            .env_remove("PODBAG_DEFAULT_IPV6_SUBNET")
            .env_remove("PODBAG_EMBEDDED_DNS")
            .env_remove("PODBAG_DNS_FILTER")
            .output()
            .unwrap()
    };
    let read = || serde_json::from_slice::<serde_json::Value>(&run(&[]).stdout).unwrap();
    let original = read();
    let first_revision = original["revision"].as_str().unwrap();
    let mut prefs = original["preferences"].clone();
    prefs["embeddedDns"] = true.into();
    let out = run(&[
        "--set",
        &prefs.to_string(),
        "--expect-revision",
        first_revision,
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let current = read();
    assert_ne!(current["revision"], first_revision);
    assert_eq!(current["preferences"], prefs);

    prefs["dnsFilter"] = "ipv6".into();
    let out = run(&[
        "--set",
        &prefs.to_string(),
        "--expect-revision",
        first_revision,
    ]);
    assert_eq!(out.status.code(), Some(125));
    assert!(
        String::from_utf8_lossy(&out.stderr)
            .contains("network settings changed after they were opened")
    );
    assert_eq!(read(), current);

    assert!(run(&["--set", &prefs.to_string()]).status.success());
    assert_eq!(read()["preferences"], prefs);
}

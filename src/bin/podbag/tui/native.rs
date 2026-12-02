//! Native operations available from the terminal dashboard.
use super::dashboard::Change;
use super::dialog::{Error, Result, Screen};
use podbag::dashboard::{app_update, cli, shell, system_tray, terminal_cli};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

struct Package {
    installer: app_update::Installer,
    desktop: PathBuf,
    cli: PathBuf,
}

impl Package {
    fn find(exe: &Path) -> Option<Self> {
        let desktop = crate::preferences::desktop_binary(exe)?
            .canonicalize()
            .ok()?;
        let installer = app_update::Installer::detect(&desktop)?;
        let cli = desktop.with_file_name(if cfg!(windows) {
            "podbag.exe"
        } else {
            "podbag"
        });
        Some(Self {
            installer,
            desktop,
            cli,
        })
    }
}

fn package_version(package: &Package, bundled_version: Option<&str>) -> Option<String> {
    // The app bundle can also be installed without its optional CLI.
    #[cfg(target_os = "macos")]
    if let app_update::Installer::MacApp(app) = &package.installer {
        let version = Command::new("/usr/bin/plutil")
            .args(["-extract", "CFBundleShortVersionString", "raw", "-o", "-"])
            .arg(app.join("Contents/Info.plist"))
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .and_then(|text| podbag::upgrade::Version::parse(&text));
        if let Some(version) = version {
            return Some(version.to_string());
        }
    }
    bundled_version
        .filter(|_| package.cli.is_file())
        .map(str::to_owned)
}

pub fn terminal_command(ui: &mut Screen, exe: &Path) -> Result<()> {
    let package = Package::find(exe).filter(|p| p.cli.is_file());
    let path = package.as_ref().map_or(exe, |p| p.cli.as_path());
    let s = terminal_cli::current(path);
    let state = if package.is_none() && s.path.is_some() {
        "other"
    } else {
        s.state
    };
    let title = ui.t("settings.terminalCommand");
    let label = ui.t(&format!("cli.state.{state}"));
    let detail = s.path.as_deref().unwrap_or(&s.target);
    let about = if package.is_some() {
        ui.t(&format!("cli.about.{state}"))
    } else {
        String::new()
    };
    ui.message(&title, &format!("{label}\n{detail}\n\n{about}"))?;
    if state == "missing" {
        if let Some(problem) = s.problem {
            return ui.message(&title, &ui.t(&format!("cli.problem.{problem}")));
        }
        let dest = ui
            .t(if cfg!(windows) {
                "cli.wherePath"
            } else {
                "cli.whereLink"
            })
            .replace("{path}", &s.target);
        ui.confirm(&dest, "cli.install")?;
        let prompt = ui.t(if package.is_some() {
            "cli.prompt"
        } else {
            "settings.terminalCommand"
        });
        if ui
            .work(&ui.t("cli.installing"), |_| {
                terminal_cli::install(path, &prompt)
            })?
            .is_some()
        {
            ui.message(&title, &ui.t("cli.done"))?;
        }
    }
    Ok(())
}

pub fn open_terminal(ui: &mut Screen) -> Result<()> {
    let none = ui.t("terminal.none");
    ui.work(&ui.t("terminal.newWindow"), |_| {
        shell::open_terminal(None).then_some(()).ok_or(none)
    })
}

/// Open the selected engine's container shell in a separate terminal.
pub fn container_shell(
    ui: &mut Screen,
    target: &podbag::client::Target,
    exe: &Path,
    id: &str,
) -> Result<()> {
    let docker = podbag::client::find_docker_cli().unwrap_or_else(|| {
        PathBuf::from(if cfg!(windows) {
            "docker.exe"
        } else {
            "docker"
        })
    });
    let command = shell::shell_command(target, exe, &docker, id)?;
    let opened = ui.work(&ui.t("terminal.newWindow"), |_| {
        Ok(shell::open_terminal(Some(&command.argv)))
    })?;
    if !opened {
        ui.message_with_copy(&ui.t("terminal.none"), &command.by_hand, &command.by_hand)?;
    }
    Ok(())
}

pub fn tray(ui: &mut Screen, exe: &Path) -> Result<()> {
    let title = ui.t("terminal.systemTray");
    let desktop =
        crate::preferences::desktop_binary(exe).ok_or_else(|| ui.t("terminal.packageRequired"))?;
    let unavailable = ui.t("terminal.trayUnavailable");
    ui.work(&title, |_| start_tray(&desktop, &unavailable))?;
    ui.message(&title, &ui.t("terminal.trayReady"))
}

fn start_tray(desktop: &Path, unavailable: &str) -> std::result::Result<(), String> {
    let running = || system_tray::running().map_err(|e| e.to_string());
    if running()? {
        return Ok(());
    }
    let mut cmd = Command::new(desktop);
    cmd.arg("--tui-tray")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", desktop.display()))?;
    let start = Instant::now();
    loop {
        if running()? {
            // Reap the child if the TUI outlives its tray.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return Ok(());
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err(unavailable.to_owned());
        }
        if start.elapsed() >= Duration::from_secs(12) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(unavailable.to_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn updates_at(ui: &mut Screen, exe: &Path, mut focus: Option<&str>) -> Result<Change> {
    let file = crate::preferences::file("update.json")?;
    let package = Package::find(exe);
    let app_cli = package
        .as_ref()
        .filter(|p| p.cli.is_file())
        .map_or(exe, |p| p.cli.as_path());
    let separate = package
        .as_ref()
        .and_then(|p| podbag::client::terminal_podbag(&p.cli));
    let read = |check| {
        let mut u = cli::updates(app_cli, Some(&file), check, super::now() as u64);
        if let Some(p) = &package {
            u.app = package_version(p, u.engine.as_deref())
                .ok_or("Cannot read the installed Desktop version")?;
            if !p.cli.is_file() {
                u.engine = None;
            }
        }
        cli::plan(
            &mut u,
            package.as_ref().map(|p| p.installer.name()),
            separate.as_deref(),
        );
        Ok(u)
    };
    let title = ui.t("settings.updates");
    let mut u = ui.work(&title, |_| read(cli::Check::Never))?;
    loop {
        let mut keys = vec!["action.inspect", "update.check"];
        if u.newer {
            keys.push("update.install");
        }
        if u.terminal_older {
            keys.push("cliUpdate.title");
        }
        if u.app_newer && u.cli_newer {
            keys.push("update.appNow");
        }
        keys.push("update.openReleases");
        let selected = match focus
            .take()
            .and_then(|action| keys.iter().copied().find(|k| *k == action))
        {
            Some(action) => action,
            None => keys[ui.menu("settings.updates", &keys)?],
        };
        match selected {
            "action.inspect" => ui.json("settings.updates", &u)?,
            "update.openReleases" => {
                open::that_detached("https://github.com/SteelCrab/podbag/releases")
                    .map_err(|e| e.to_string())?;
            }
            "update.check" => {
                u = ui.work(&ui.t("update.check"), |_| read(cli::Check::Now))?;
                if let Some(err) = &u.error {
                    return Err(Error::Failed(err.clone()));
                }
                let message = if u.newer {
                    ui.t("update.available")
                        .replace("{version}", u.latest.as_deref().unwrap_or(""))
                } else {
                    ui.t("update.upToDate")
                };
                ui.message(&title, &message)?;
            }
            action => {
                let reconcile = action == "cliUpdate.title";
                let version = if reconcile {
                    &u.app
                } else {
                    u.latest
                        .as_ref()
                        .ok_or("Missing release version".to_owned())?
                };
                if !version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
                    || podbag::upgrade::Version::parse(version).is_none()
                {
                    return Err(Error::Failed("Invalid release version".into()));
                }
                let updating_app = !reconcile && u.app_newer;
                let updating_cli = reconcile || (action == "update.install" && u.cli_newer);
                let detail = if reconcile {
                    ui.t("cliUpdate.text")
                        .replace("{path}", u.terminal.as_deref().unwrap_or("podbag"))
                        .replace("{terminal}", u.terminal_version.as_deref().unwrap_or(""))
                        .replace("{app}", version)
                } else {
                    let about = if updating_app {
                        ui.t(if updating_cli {
                            "update.appSelfTerminal"
                        } else {
                            "update.appSelf"
                        })
                    } else {
                        String::new()
                    };
                    format!("podbag → {version}\n{about}")
                };
                ui.confirm(&detail, action)?;
                if updating_cli {
                    let path = cli::cli_to_upgrade(app_cli, package.is_some(), separate.as_deref())
                        .ok_or("Cannot find the terminal command".to_owned())?;
                    let pin = package.as_ref().map(|_| version.as_str());
                    let r = ui.work(&ui.t("update.installing"), |_| {
                        Ok(cli::upgrade_to(&path, pin))
                    })?;
                    if !r.ok {
                        let cmd = r.command.map(|c| {
                            pin.map_or_else(|| c.clone(), |v| format!("{c} --version {v}"))
                        });
                        let error = [Some(r.output.as_str()), cmd.as_deref()]
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                            .join("\n");
                        ui.message_with_copy(
                            &ui.t("update.failed"),
                            &error,
                            cmd.as_deref().unwrap_or(&error),
                        )?;
                        #[cfg(unix)]
                        if r.needs_admin {
                            ui.confirm(&ui.t("update.needsAdmin"), "update.openTerminal")?;
                            return Ok(Change::UpgradeTerminal {
                                exe: path,
                                version: pin.map(str::to_string),
                            });
                        }
                        continue;
                    }
                    if !updating_app {
                        ui.message_with_copy(&ui.t("update.done"), &r.output, &r.output)?;
                        return Ok(Change::None);
                    }
                }
                if updating_app {
                    let package = package
                        .as_ref()
                        .ok_or("Missing desktop package".to_owned())?;
                    let wanted = podbag::upgrade::Version::parse(version)
                        .ok_or("Invalid release version".to_owned())?;
                    let current = podbag::upgrade::Version::parse(&u.app)
                        .ok_or("Invalid installed version".to_owned())?;
                    ui.work(&ui.t("update.restarting"), |_| {
                        system_tray::quit_for_update().map_err(|e| e.to_string())?;
                        app_update::install_for(
                            &package.installer,
                            Some(&wanted),
                            &current,
                            &package.desktop,
                        )?
                        .spawn()
                    })?;
                    return Ok(Change::Quit);
                }
                return Ok(Change::None);
            }
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn updates_read_the_installed_bundle_even_when_the_terminal_runs_another_version() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("podbag.app");
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(app.join("Contents/Info.plist"), r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>1.2.3</string></dict></plist>"#).unwrap();
        let package = Package {
            installer: app_update::Installer::MacApp(app),
            desktop: macos.join("podbag-desktop"),
            cli: macos.join("podbag"),
        };
        assert_eq!(
            package_version(&package, Some("0.3.0")).as_deref(),
            Some("1.2.3")
        );
    }
}

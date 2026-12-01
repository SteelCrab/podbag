use crate::args::Cli;
use clap::{Command, CommandFactory, ValueEnum};
use clap_complete::{Generator, shells};
use std::io::{self, Write};

#[derive(Clone, Copy, ValueEnum)]
pub enum Format {
    Bash,
    Elvish,
    Fish,
    #[value(alias = "nu")]
    Nushell,
    #[value(name = "powershell", alias = "pwsh")]
    PowerShell,
    Zsh,
    /// A Carapace spec for other shells, including Tcsh, Xonsh, Oil and Cmd with Clink
    Carapace,
}

// Some generators include hidden arguments and commands. Give them the public
// command tree so private helpers never appear in the terminal.
fn public_command(cmd: &Command) -> Command {
    #[cfg(any(target_os = "macos", windows))]
    if cmd.get_name() == "vm" {
        return vm_command();
    }

    let mut public = Command::new(cmd.get_name().to_owned())
        .visible_aliases(cmd.get_visible_aliases().map(str::to_owned))
        .args(
            cmd.get_arguments()
                .filter(|arg| !arg.is_hide_set())
                .cloned(),
        )
        .subcommands(
            cmd.get_subcommands()
                .filter(|sub| !sub.is_hide_set())
                .map(public_command),
        );

    if let Some(about) = cmd.get_about() {
        public = public.about(about.clone());
    }
    if let Some(version) = cmd.get_version() {
        public = public.version(version.to_owned());
    }
    public
}

#[cfg(any(target_os = "macos", windows))]
fn vm_command() -> Command {
    use clap::arg;
    let vm = Command::new("vm")
        .subcommand(Command::new("start"))
        .subcommand(Command::new("stop"))
        .subcommand(Command::new("status").arg(arg!(--json)));
    #[cfg(windows)]
    let vm = vm
        .subcommand(Command::new("restart"))
        .subcommand(Command::new("rm"));
    #[cfg(target_os = "macos")]
    let vm = vm
        .subcommand(Command::new("restart").arg(arg!(--yes).short('y')))
        .subcommand(Command::new("logs"))
        .subcommand(Command::new("resources").args([arg!([CPUS]), arg!([MEMORY_MIB])]))
        .subcommand(Command::new("set").args([
            arg!(--cpus <N>),
            arg!(--memory <SIZE>),
            arg!(--idle <TIME>),
            arg!(--share <PATH> ...),
            arg!(--"no-shares"),
            arg!(--restart),
            arg!(--yes).short('y'),
        ]))
        .subcommand(Command::new("sync").subcommands([
            Command::new("list"),
            Command::new("add").args([arg!(<NAME>), arg!(<PATH>)]),
            Command::new("now").arg(arg!(<NAME>)),
            Command::new("remove").arg(arg!(<NAME>)),
        ]))
        .subcommand(Command::new("storage").subcommands([
            Command::new("grow").arg(arg!(<GIB>)),
            Command::new("move").arg(arg!(<PATH>)),
        ]));
    vm
}

pub fn print(shell: Format) -> i32 {
    let mut cmd = public_command(&Cli::command()).bin_name("podbag");
    cmd.build();
    let generator: &dyn Generator = match shell {
        Format::Bash => &shells::Bash,
        Format::Elvish => &shells::Elvish,
        Format::Fish => &shells::Fish,
        Format::Nushell => &clap_complete_nushell::Nushell,
        Format::PowerShell => &shells::PowerShell,
        Format::Zsh => &shells::Zsh,
        Format::Carapace => &carapace_spec_clap::Spec,
    };
    // The Carapace generator assumes an infallible writer.
    let mut script = Vec::new();
    if let Err(err) = generator
        .try_generate(&cmd, &mut script)
        .and_then(|()| io::stdout().lock().write_all(&script))
        && err.kind() != io::ErrorKind::BrokenPipe
    {
        eprintln!("podbag: cannot write completions: {err}");
        return 1;
    }
    0
}

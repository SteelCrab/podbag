//! Terraform CLI jobs on the local Podbag engine.
use std::{path::Path, process::Command};

pub const IMAGE: &str = "docker.io/hashicorp/terraform:1.10.0";
pub const DEFAULT_AWS_VERSION: &str = "5.0.0";
const STORE: &str = "podbag-desktop-terraform-v1:/store";

pub struct Reply {
    pub log: String,
    pub usage: Option<MirrorUsage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MirrorUsage {
    pub project_file_bytes: u64,
    pub allocated_bytes: u64,
}

pub fn mib(bytes: u64) -> String {
    format!("{:.2} MiB", bytes as f64 / 1_048_576.)
}

impl MirrorUsage {
    pub fn percent_change(self) -> Option<String> {
        if self.project_file_bytes == 0 {
            return None;
        }
        let delta = self.project_file_bytes.abs_diff(self.allocated_bytes);
        let percent = 100. * delta as f64 / self.project_file_bytes as f64;
        Some(if delta > 0 && percent < 0.1 {
            "<0.1%".into()
        } else {
            format!("{percent:.1}%")
        })
    }

    fn from_report(line: &str) -> Option<Self> {
        let (bytes, kib) = line.strip_prefix("PODBAG_MIRROR_USAGE ")?.split_once(' ')?;
        Some(Self {
            project_file_bytes: bytes.parse().ok()?,
            allocated_bytes: kib.parse::<u64>().ok()?.checked_mul(1024)?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
pub enum Action {
    Init,
    Validate,
    Plan,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::Validate => "validate",
            Self::Plan => "plan",
        }
    }
}

fn output(mut cmd: Command) -> Result<String, String> {
    let result = cmd.output().map_err(|e| e.to_string())?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    if result.status.success() {
        Ok(text)
    } else {
        Err(format!("{}\n{text}", result.status))
    }
}

fn container(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.args([
        "run",
        "--rm",
        "-e",
        "CHECKPOINT_DISABLE=1",
        "--entrypoint",
        "/bin/sh",
    ]);
    cmd
}

pub fn run(
    program: &Path,
    directory: &Path,
    version: &str,
    action: Action,
) -> Result<Reply, String> {
    if !directory.is_absolute() {
        return Err("Enter an absolute project directory.".into());
    }
    let root = directory.canonicalize().map_err(|e| e.to_string())?;
    let project = root
        .to_str()
        .ok_or("The project path must contain valid Unicode.")?;
    // The Windows CLI translates drive paths into WSL paths before mounting.
    #[cfg(windows)]
    let project = project.strip_prefix(r"\\?\").unwrap_or(project);
    #[cfg(not(windows))]
    if project.contains(':') {
        return Err("Podbag bind mounts do not support a colon in the project path.".into());
    }
    if !root
        .read_dir()
        .map_err(|e| e.to_string())?
        .flatten()
        .any(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            (n.ends_with(".tf") || n.ends_with(".tf.json")) && e.path().is_file()
        })
    {
        return Err("No Terraform configuration in this directory.".into());
    }
    let mut log = String::new();
    let mut usage = None;
    if action == Action::Init && !version.is_empty() {
        if version.split('.').count() != 3
            || !version
                .split('.')
                .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("Enter an exact AWS provider version, for example 5.0.0.".into());
        }
        let mut create = Command::new(program);
        create.args(["volume", "create", "podbag-desktop-terraform-v1"]);
        output(create)?;
        let mut seed = container(program);
        seed.args([
            "-v",
            STORE,
            IMAGE,
            "-ec",
            include_str!("prepare.sh"),
            "seed",
            version,
            project,
        ]);
        for line in output(seed)?.lines() {
            if let Some(reading) = MirrorUsage::from_report(line) {
                usage = Some(reading);
            } else {
                log.push_str(line);
                log.push('\n');
            }
        }
    }
    let mut cmd = container(program);
    cmd.args(["-v", &format!("{project}:/work"), "-w", "/work"]);
    let script = if !version.is_empty() {
        cmd.args(["-v", &format!("{STORE}:ro")]);
        r#"project=$(printf '%s' "$1" | sha256sum | cut -d' ' -f1)
export TF_CLI_CONFIG_FILE=/tmp/terraform.rc
printf 'provider_installation {\n filesystem_mirror {\n path = "/store/projects/%s"\n include = ["hashicorp/aws"]\n }\n direct {\n exclude = ["hashicorp/aws"]\n }\n}\n' "$project" > "$TF_CLI_CONFIG_FILE"
shift
exec terraform "$@""#
    } else {
        r#"shift; exec terraform "$@""#
    };
    cmd.args([
        IMAGE,
        "-ec",
        script,
        "terraform",
        project,
        action.name(),
        "-no-color",
    ]);
    if action != Action::Validate {
        cmd.arg("-input=false");
    }
    log.push_str(&output(cmd)?);
    Ok(Reply { log, usage })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(project_file_bytes: u64, allocated_bytes: u64) -> MirrorUsage {
        MirrorUsage {
            project_file_bytes,
            allocated_bytes,
        }
    }

    #[test]
    fn percent_change_text() {
        let cases = [
            ("zero baseline", usage(0, 4096), None),
            ("zero baseline and zero allocation", usage(0, 0), None),
            ("equal sizes", usage(1_000_000, 1_000_000), Some("0.0%")),
            (
                "change below 0.1% (up)",
                usage(1_000_000, 1_000_999),
                Some("<0.1%"),
            ),
            (
                "change below 0.1% (down)",
                usage(1_000_000, 999_001),
                Some("<0.1%"),
            ),
            ("exactly 0.1%", usage(1_000, 1_001), Some("0.1%")),
            ("50% larger", usage(1_000_000, 1_500_000), Some("50.0%")),
            ("50% smaller", usage(1_000_000, 500_000), Some("50.0%")),
        ];
        for (name, input, expected) in cases {
            assert_eq!(input.percent_change().as_deref(), expected, "{name}");
        }
    }
}

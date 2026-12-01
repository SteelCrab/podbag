#![cfg(target_os = "linux")]
mod common;

use common::*;
use std::fs;
use std::io::{Cursor, Read};
use std::process::{Command, Output};

fn ok(output: &Output) -> String {
    assert!(output.status.success(), "{}", stderr(output));
    stdout(output)
}

#[test]
fn independent_sandboxes_stream_commands_export_changes_and_remove_resources() {
    let sb = Sandbox::with_env("PODBAG_AGENT_FIXTURE_SECRET", "host-only");
    let workspace = sb.tmp.path().join("source");
    fs::create_dir(&workspace).unwrap();
    fs::write(workspace.join("input"), "source\n").unwrap();
    fs::write(sb.tmp.path().join("outside"), "outside\n").unwrap();
    std::os::unix::fs::symlink("../outside", workspace.join("external")).unwrap();

    let image_archive = sb.tmp.path().join("alpine.tar");
    ok(&Command::new("tar")
        .args(["-C", &rootfs(), "-cf"])
        .arg(&image_archive)
        .arg(".")
        .output()
        .unwrap());
    ok(&sb
        .podbag()
        .args(["image", "import"])
        .arg(&image_archive)
        .arg("sandbox-fixture:local")
        .output()
        .unwrap());
    let sandbox = |args: &[&str]| sb.podbag().arg("sandbox").args(args).output().unwrap();
    for name in ["agent-one", "agent-two"] {
        ok(&sandbox(&[
            "create",
            "--name",
            name,
            "--image",
            "sandbox-fixture:local",
            "--workspace",
            workspace.to_str().unwrap(),
        ]));
    }
    let command = sandbox(&[
        "exec",
        "agent-one",
        "--",
        "sh",
        "-ec",
        r#"test "$PWD" = /workspace
test "$(cat input)" = source
test -L external && test ! -e external
test -z "${PODBAG_AGENT_FIXTURE_SECRET:-}"
routes4=$(ip route show default)
routes6=$(ip -6 route show default)
test -z "$routes4$routes6"
for interface in /sys/class/net/*; do
    test "${interface##*/}" = lo || test "$(cat "$interface/operstate")" != up
done
grep -q '^CapEff:[[:space:]]*0000000000000000$' /proc/self/status
grep -q '^NoNewPrivs:[[:space:]]*1$' /proc/self/status
test "$(cat /sys/fs/cgroup/memory.max)" = 1073741824
test "$(cat /sys/fs/cgroup/cpu.max)" = '100000 100000'
test "$(cat /sys/fs/cgroup/pids.max)" = 256
printf 'changed\n' > input
printf 'working\n'
printf 'diagnostic\n' >&2
exit 17"#,
    ]);
    assert_eq!(command.status.code(), Some(17), "{}", stderr(&command));
    assert_eq!(stdout(&command).trim(), "working");
    assert!(stderr(&command).contains("diagnostic"));
    assert_eq!(
        ok(&sandbox(&["exec", "agent-two", "--", "cat", "input"])).trim(),
        "source"
    );
    assert_eq!(
        fs::read_to_string(workspace.join("input")).unwrap(),
        "source\n"
    );

    ok(&sandbox(&["stop", "agent-one"]));
    let export = sandbox(&["export", "agent-one"]);
    assert!(export.status.success(), "{}", stderr(&export));
    let mut archive = tar::Archive::new(Cursor::new(export.stdout));
    let mut entry = archive
        .entries()
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.path().unwrap().as_ref() == std::path::Path::new("workspace/input"))
        .expect("exported workspace input");
    let mut contents = String::new();
    entry.read_to_string(&mut contents).unwrap();
    assert_eq!(contents, "changed\n");

    ok(&sandbox(&["start", "agent-one"]));
    assert_eq!(
        ok(&sandbox(&["exec", "agent-one", "--", "cat", "input"])).trim(),
        "changed"
    );
    ok(&sandbox(&["rm", "--force", "agent-one"]));
    ok(&sandbox(&["rm", "--force", "agent-two"]));
    let list = sb.podbag().args(["ps", "-aq"]).output().unwrap();
    assert!(ok(&list).trim().is_empty());
    assert!(!sandbox(&["exec", "agent-one", "true"]).status.success());

    ok(&sb
        .podbag()
        .args([
            "create",
            "--name",
            "ordinary",
            "sandbox-fixture:local",
            "true",
        ])
        .output()
        .unwrap());
    let unrelated = sandbox(&["rm", "--force", "ordinary"]);
    assert!(!unrelated.status.success());
    assert!(stderr(&unrelated).contains("not a Podbag sandbox"));
    ok(&sb.podbag().args(["rm", "ordinary"]).output().unwrap());
}

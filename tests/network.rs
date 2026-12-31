#![cfg(target_os = "linux")]
//! Local network inspection and optional Docker Hub checks (PODBAG_TEST_NETWORK=1).

mod common;
use common::*;

fn enabled() -> bool {
    std::env::var("PODBAG_TEST_NETWORK").as_deref() == Ok("1")
}

#[test]
fn network_inspect_reports_builtin_host_and_none() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new();
    let list = sb.podbag().args(["network", "ls"]).output()?;
    assert!(list.status.success(), "{}", stderr(&list));
    let table = stdout(&list);
    for (name, driver) in [("host", "host"), ("none", "null")] {
        let out = sb.podbag().args(["network", "inspect", name]).output()?;
        assert!(out.status.success(), "{name}: {}", stderr(&out));
        let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        assert_eq!(v["Name"], name);
        assert_eq!(v["Driver"], driver);
        assert_eq!(v["Scope"], "local");
        let id = v["Id"].as_str().ok_or("missing network ID")?;
        let short = table
            .lines()
            .find_map(|line| {
                let mut cells = line.split_whitespace();
                let id = cells.next()?;
                (cells.next()? == name && cells.next()? == driver).then_some(id)
            })
            .ok_or_else(|| format!("{name} not listed in {table}"))?;
        assert_eq!(short.len(), 12);
        assert!(id.starts_with(short), "{name}: {id} and {short}");
    }
    let missing = sb
        .podbag()
        .args(["network", "inspect", "unknown-network"])
        .output()?;
    assert_eq!(missing.status.code(), Some(125), "{}", stderr(&missing));
    assert!(missing.stdout.is_empty());
    Ok(())
}

#[test]
fn runs_alpine_from_docker_hub() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    let out = sb
        .podbag()
        .args(["run", "alpine", "cat", "/etc/os-release"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("Alpine"), "{}", stdout(&out));
}

#[test]
fn runs_a_glibc_image_from_docker_hub() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    let out = sb
        .podbag()
        .args([
            "run",
            "debian:stable-slim",
            "sh",
            "-c",
            "cat /etc/os-release; ls /lib/*/libc.so.6",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("Debian"), "{}", stdout(&out));
    assert!(stdout(&out).contains("libc.so.6"), "{}", stdout(&out));
}

#[test]
fn check_image_passes_alpine_and_debian() {
    if !enabled() {
        return;
    }
    let sb = Sandbox::new();
    for image in ["alpine", "debian:stable-slim"] {
        let out = sb.podbag().args(["pull", image]).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let out = sb.podbag().args(["check-image", image]).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{image}: {}", stdout(&out));
        assert!(
            stdout(&out).contains("no problems found"),
            "{image}: {}",
            stdout(&out)
        );
    }
}

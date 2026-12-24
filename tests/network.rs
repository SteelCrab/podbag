#![cfg(target_os = "linux")]
//! Pulls real images from Docker Hub. Runs only with PODBAG_TEST_NETWORK=1.

mod common;
use common::*;

fn enabled() -> bool {
    std::env::var("PODBAG_TEST_NETWORK").as_deref() == Ok("1")
}

#[test]
fn network_inspect_reports_builtin_host_and_none() {
    // A fresh store has no record of these two, but `network ls` lists them.
    let sb = Sandbox::new();
    for (name, driver) in [("host", "host"), ("none", "null")] {
        let out = sb
            .podbag()
            .args(["network", "inspect", name])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{name}: {}", stderr(&out));
        let v: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
        assert_eq!(v["Name"], name, "{}", stdout(&out));
        assert_eq!(v["Driver"], driver, "{}", stdout(&out));
    }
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

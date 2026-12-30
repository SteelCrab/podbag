use super::{Project, Result};
use podbag::client::fake::{FakeEngine, json};
use serde_json::json;
use std::io::Write;

fn project() -> Result<Project> {
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(
        b"services:
  web:
    image: alpine
    volumes: [data:/srv]
volumes:
  data: {}
",
    )?;
    Project::load(
        vec![file.path().into()],
        &[],
        Some("test".into()),
        super::Selection::default(),
    )
}

#[test]
fn down_does_not_remove_a_foreign_volume() -> Result<()> {
    let engine = FakeEngine::start(|_, path| match path {
        "/volumes/test_data" => json(
            200,
            json!({"Name":"test_data","Labels":{"io.podbag.compose.project":"other"}}),
        ),
        _ => json(404, json!({})),
    });
    let error = match project()?.down(&engine.client, true, None) {
        Err(error) => error,
        Ok(()) => return Err("accepted a foreign volume".into()),
    };
    assert!(
        error.to_string().contains("test_data does not belong"),
        "{error}"
    );
    assert!(
        engine
            .requests()
            .iter()
            .all(|line| line.starts_with("GET "))
    );
    Ok(())
}

#[test]
fn down_does_not_stop_an_unlabelled_container() -> Result<()> {
    let engine =
        FakeEngine::start(|_, _| json(200, json!({"Name":"/test-web-1","Config":{"Labels":{}}})));
    let error = match project()?.down(&engine.client, false, Some(0)) {
        Err(error) => error,
        Ok(()) => return Err("accepted an unrelated container".into()),
    };
    assert!(
        error.to_string().contains("test-web-1 does not belong"),
        "{error}"
    );
    assert_eq!(engine.requests(), ["GET /containers/test-web-1/json"]);
    Ok(())
}

#[test]
fn failed_start_reports_the_start_and_cleanup_errors() -> Result<()> {
    let engine = FakeEngine::start(|method, path| match (method, path) {
        ("GET", "/images/alpine/json") => json(200, json!({})),
        ("GET", _) => json(404, json!({})),
        ("POST", "/networks/create") => json(201, json!({"Id":"network"})),
        ("POST", "/volumes/create") => {
            json(201, json!({"Labels":{"io.podbag.compose.project":"test"}}))
        }
        ("POST", "/containers/create?name=test-web-1") => json(201, json!({"Id":"abc"})),
        ("POST", "/containers/abc/start") => json(500, json!({"message":"port in use"})),
        ("DELETE", "/containers/abc?force=1") => json(500, json!({"message":"cleanup failed"})),
        _ => json(400, json!({"message":"unexpected request"})),
    });
    let error = match project()?.up(&engine.client, None) {
        Err(error) => error.to_string(),
        Ok(()) => return Err("startup unexpectedly succeeded".into()),
    };
    assert!(
        error.contains("port in use") && error.contains("cleanup failed"),
        "{error}"
    );
    Ok(())
}

#[test]
fn missing_override_keeps_the_path_and_io_error() -> Result<()> {
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => return Err(error.into()),
    };
    let missing = dir.path().join("missing.yaml");
    let error = match Project::load(
        vec![missing.clone()],
        &[],
        None,
        super::Selection::default(),
    ) {
        Ok(_) => return Err("accepted missing file".into()),
        Err(error) => error,
    };
    let file = match error.downcast_ref::<super::files::FileError>() {
        Some(file) => file,
        None => return Err(error),
    };
    assert_eq!(file.path, missing);
    let cause = match file.source.downcast_ref::<std::io::Error>() {
        Some(cause) => cause,
        None => return Err(error),
    };
    assert_eq!(cause.kind(), std::io::ErrorKind::NotFound);
    Ok(())
}

#[test]
fn failed_replacement_restores_the_previous_container() -> Result<()> {
    let mut project = match project() {
        Ok(project) => project,
        Err(error) => return Err(error),
    };
    match project.services.first_mut() {
        Some(service) => service.build = Some(super::build::Build::default()),
        None => return Err("missing web service".into()),
    }
    let id = "a".repeat(64);
    let old = id.clone();
    let engine = FakeEngine::start(move |method, path| match (method, path) {
        ("GET", "/networks/test_default") => json(
            200,
            json!({
                "Name":"test_default","Labels":{"io.podbag.compose.project":"test"}
            }),
        ),
        ("GET", "/volumes/test_data") => json(
            200,
            json!({
                "Name":"test_data","Labels":{"io.podbag.compose.project":"test"}
            }),
        ),
        ("GET", "/containers/test-web-1/json") => json(
            200,
            json!({
                "Name":"/test-web-1", "Id":old, "Image":"first", "State":{"Running":true},
                "Config":{"Labels":{"io.podbag.compose.project":"test","io.podbag.compose.service":"web"}}
            }),
        ),
        ("GET", "/images/alpine/json") => json(200, json!({"Id":"second"})),
        ("POST", "/containers/create?name=test-web-1") => {
            json(500, json!({"message":"invalid mount"}))
        }
        ("POST", _) => (204, "text/plain", Vec::new()),
        _ => json(400, json!({"message":"unexpected request"})),
    });
    match project.up(&engine.client, None) {
        Ok(()) => return Err("accepted failed replacement".into()),
        Err(error) => assert_eq!(error.to_string(), "invalid mount"),
    }
    let requests = engine.requests();
    assert!(
        requests.ends_with(&[
            format!("POST /containers/{id}/rename?name=test-web-1"),
            format!("POST /containers/{id}/start"),
        ]),
        "{requests:?}"
    );
    assert!(!requests.iter().any(|r| r.starts_with("DELETE ")));
    Ok(())
}

#[test]
fn targeting_a_service_includes_its_dependencies_and_only_their_resources() -> Result<()> {
    let dir = match tempfile::tempdir() {
        Ok(dir) => dir,
        Err(error) => return Err(error.into()),
    };
    let file = dir.path().join("compose.yml");
    let source = r#"
name: test
services:
  web: {image: alpine, depends_on: [db], profiles: [dev]}
  db: {image: alpine, depends_on: [seed], profiles: [dev], volumes: [data:/db]}
  seed: {image: alpine}
  other: {image: alpine, profiles: [dev], env_file: missing.env, networks: [ci], volumes: [cache:/srv]}
networks: {ci: {}}
volumes: {cache: {}, data: {}}
"#;
    match std::fs::write(&file, source) {
        Ok(()) => (),
        Err(error) => return Err(error.into()),
    }
    let selection = super::Selection {
        targets: &["web".into()],
        ..Default::default()
    };
    let project = match Project::load(vec![file], &[], None, selection) {
        Ok(project) => project,
        Err(error) => return Err(error),
    };
    let keys: Vec<_> = project.services.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["seed", "db", "web"]);
    assert_eq!(project.networks, ["default".to_owned()].into());
    assert_eq!(project.volumes, ["data".to_owned()].into());
    Ok(())
}

#[test]
fn ps_json_writes_container_details() -> Result<()> {
    let id = "a".repeat(64);
    let container_id = id.clone();

    let engine = FakeEngine::start(move |method, path| match (method, path) {
        ("GET", "/containers/test-web-1/json") => json(
            200,
            json!({
                "Id": container_id,
                "Name": "/test-web-1",
                "State": {"Running": true, "Status": "running"},
                "Config": {
                    "Image": "alpine",
                    "Labels": {
                        "io.podbag.compose.project": "test",
                        "io.podbag.compose.service": "web"
                    }
                }
            }),
        ),
        _ => json(400, json!({"message": "unexpected request"})),
    });

    let mut output = Vec::new();
    project()?.ps(&engine.client, false, Some("json"), &mut output)?;

    let row: serde_json::Value = serde_json::from_slice(&output)?;
    assert_eq!(
        row,
        json!({
            "ID": id,
            "Name": "test-web-1",
            "Service": "web",
            "Image": "alpine",
            "State": "running"
        })
    );
    Ok(())
}

/// Load `source` as the project's only Compose file.
fn load_source(source: &str) -> Result<Project> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("compose.yml");
    std::fs::write(&file, source)?;
    Project::load(vec![file], &[], None, super::Selection::default())
}

#[test]
fn extension_fields_are_ignored_and_their_anchors_still_apply() -> Result<()> {
    let project = load_source(
        r#"
name: test
x-anything: hello
x-environment: &environment
  SHARED: "1"
services:
  web:
    image: alpine
    x-note: ignored
    environment: *environment
    depends_on:
      db: {condition: service_started, x-note: ignored}
  db:
    image: alpine
    environment: {x-kept: "2"}
    healthcheck: {test: [CMD, "true"], x-note: ignored}
networks:
  ci: {x-note: ignored}
volumes:
  data: {x-note: ignored}
"#,
    )?;
    let keys: Vec<_> = project.services.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(keys, ["db", "web"]);
    let web = &project.services[1];
    assert_eq!(web.config["Env"], json!(["SHARED=1"]));
    // A variable is named by the user, so an x- name is not an extension.
    let db = &project.services[0];
    assert_eq!(db.config["Env"], json!(["x-kept=2"]));
    assert_eq!(db.config["Healthcheck"]["Test"], json!(["CMD", "true"]));
    assert!(project.networks.contains("ci"), "{:?}", project.networks);
    assert_eq!(project.volumes, ["data".to_owned()].into());
    // `compose config` prints the file as it was, extensions included.
    assert_eq!(project.source["x-anything"], "hello");
    Ok(())
}

#[test]
fn extension_payloads_merge_without_the_rules_for_service_fields() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let base = dir.path().join("compose.yml");
    std::fs::write(
        &base,
        r#"
name: test
x-shared: {volumes: [cache], ports: [{target: 80}]}
services:
  x-web:
    image: alpine
    command: [sleep, "1"]
    volumes: ["one:/data"]
    healthcheck: {test: [CMD, "false"]}
    x-note: {volumes: [cache]}
volumes: {one: {}, two: {}}
"#,
    )?;
    let extra = dir.path().join("compose.override.yml");
    std::fs::write(
        &extra,
        r#"
x-shared: {volumes: [cache, logs], ports: [{target: 81}]}
services:
  x-web:
    command: [sleep, "2"]
    volumes: ["two:/data"]
    healthcheck: {test: [CMD, "true"]}
    x-note: {volumes: [logs]}
"#,
    )?;
    let project = Project::load(vec![base, extra], &[], None, super::Selection::default())?;
    let shared = serde_json::to_value(&project.source["x-shared"])?;
    assert_eq!(
        shared,
        json!({"volumes": ["cache", "logs"], "ports": [{"target": 80}, {"target": 81}]})
    );
    // A service may be named x-…: its own fields keep their rules.
    let service = serde_json::to_value(&project.source["services"]["x-web"])?;
    assert_eq!(service["volumes"], json!(["two:/data"]));
    assert_eq!(service["command"], json!(["sleep", "2"]));
    assert_eq!(service["healthcheck"]["test"], json!(["CMD", "true"]));
    assert_eq!(service["x-note"]["volumes"], json!(["cache", "logs"]));
    Ok(())
}

#[test]
fn unknown_fields_other_than_extensions_are_still_rejected() -> Result<()> {
    for (source, field) in [
        (
            "anything: hello\nservices: {web: {image: alpine}}\n",
            "anything",
        ),
        (
            "services: {web: {image: alpine, imagee: alpine}}\n",
            "imagee",
        ),
        (
            "services: {web: {image: alpine, healthcheck: {test: [CMD, \"true\"], retry: 1}}}\n",
            "retry",
        ),
    ] {
        let error = match load_source(source) {
            Ok(_) => return Err(format!("accepted `{field}`").into()),
            Err(error) => error.to_string(),
        };
        assert!(
            error.contains(&format!("unknown field `{field}`")),
            "{error}"
        );
    }
    Ok(())
}

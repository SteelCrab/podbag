//! Run a container from the form: create and start it, and pull the image first when the
//! engine does not have it. Tested against fake engines.

use crate::client::{ApiError, Choice, Client, RunSpec, Target, split_tag};
use std::borrow::Cow;

/// Pull `reference`, with the login for its registry when there is one and the engine is
/// local (`auth` gives it; it is a secret and goes nowhere else).
pub fn pull(
    client: &Client,
    target: &Target,
    reference: &str,
    auth: impl Fn(&str) -> Option<String>,
    progress: impl FnMut(&str),
) -> Result<(), String> {
    let login = if target.allows_registry_auth() {
        auth(reference)
    } else {
        None
    };
    client
        .pull_auth(reference, login.as_deref(), progress)
        .map_err(|e| e.message)
}

/// A command line as words: spaces split words; quotes and a backslash keep them. None
/// when a quote is not closed.
pub fn split_command(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' && matches!(chars.peek(), Some('"' | '\\')) {
                word.get_or_insert_default().extend(chars.next());
            } else {
                word.get_or_insert_default().push(c);
            }
        } else if c == '\'' || c == '"' {
            quote = Some(c);
            word.get_or_insert_default();
        } else if c == '\\' && chars.peek().is_some() {
            word.get_or_insert_default().extend(chars.next());
        } else if c.is_whitespace() {
            words.extend(word.take());
        } else {
            word.get_or_insert_default().push(c);
        }
    }
    if quote.is_some() {
        return None;
    }
    words.extend(word);
    Some(words)
}

/// The engine does not have the image: `404 No such image` (Docker, podbag) or `image
/// not known` (Podman).
fn missing_image(e: &ApiError) -> bool {
    let message = e.message.to_ascii_lowercase();
    e.status == 404 && (message.contains("no such image") || message.contains("image not known"))
}

/// The reference to pull: the image with `:latest` when it names no tag or digest. A pull
/// without a tag would get every tag.
pub fn pull_reference(image: &str) -> String {
    let image = image.trim();
    match split_tag(image) {
        (_, None) if !image.contains('@') => format!("{image}:latest"),
        _ => image.to_string(),
    }
}

/// Check the form and prepare its bind sources for the selected engine.
pub fn prepare<'a>(spec: &'a RunSpec, choice: &Choice) -> Result<Cow<'a, RunSpec>, String> {
    spec.check()?;
    let mut prepared = Cow::Borrowed(spec);
    if cfg!(windows) && *choice == Choice::Podbag {
        for (i, mount) in spec.volumes.iter().enumerate() {
            let source = mount.source.trim();
            if crate::wsl::is_drive_path(source) {
                prepared.to_mut().volumes[i].source = crate::wsl::wsl_path(source)?;
            }
        }
    }
    Ok(prepared)
}

/// Create and start the container; gives its id. A missing image is pulled first, with
/// the login for its registry when the engine is local (`auth`, as in the pull panel).
pub fn run(
    client: &Client,
    target: &Target,
    spec: &RunSpec,
    auth: impl Fn(&str) -> Option<String>,
    progress: impl FnMut(&str),
) -> Result<String, String> {
    let spec = prepare(spec, &target.choice)?;
    match client.run_container(&spec) {
        Err(e) if missing_image(&e) => {
            pull(client, target, &pull_reference(&spec.image), auth, progress)?;
            client.run_container(&spec).map_err(|e| e.message)
        }
        result => result.map_err(|e| e.message),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::client::PublishedPort;
    use crate::client::fake::{FakeEngine, json};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn local(engine: &FakeEngine) -> Target {
        Target {
            choice: Choice::Docker,
            endpoint: engine.client.endpoint.clone(),
        }
    }

    fn spec(image: &str) -> RunSpec {
        RunSpec {
            image: image.into(),
            name: "web".into(),
            ports: vec![PublishedPort {
                host: 8080,
                container: 80,
                protocol: "tcp".into(),
            }],
            ..RunSpec::default()
        }
    }

    #[test]
    fn pull_references_name_a_tag() {
        assert_eq!(pull_reference(" nginx "), "nginx:latest");
        assert_eq!(pull_reference("nginx:alpine"), "nginx:alpine");
        assert_eq!(
            pull_reference("localhost:5000/team/app"),
            "localhost:5000/team/app:latest"
        );
        assert_eq!(pull_reference("ghcr.io/me/app:1"), "ghcr.io/me/app:1");
        assert_eq!(
            pull_reference("alpine@sha256:0123abcd"),
            "alpine@sha256:0123abcd"
        );
    }

    #[test]
    fn an_image_the_engine_has_runs_at_once() {
        let engine = FakeEngine::start(|_, path| match path {
            "/containers/create?name=web" => json(201, serde_json::json!({"Id": "abc123"})),
            _ => (204, "text/plain", Vec::new()),
        });
        let id = run(
            &engine.client,
            &local(&engine),
            &spec("nginx:alpine"),
            |_| panic!("no pull, no login"),
            |_| panic!("no pull"),
        )
        .unwrap();
        assert_eq!(id, "abc123");
        assert_eq!(
            engine.requests(),
            [
                "POST /containers/create?name=web",
                "POST /containers/abc123/start"
            ]
        );
    }

    #[test]
    fn a_missing_image_is_pulled_with_the_login_then_run() {
        let pulled = Arc::new(AtomicBool::new(false));
        let have = pulled.clone();
        let engine = FakeEngine::start(move |_, path| match path {
            p if p.starts_with("/images/create") => {
                have.store(true, Ordering::SeqCst);
                (
                    200,
                    "application/json",
                    b"{\"status\":\"Pulling from me/app\",\"id\":\"1\"}\n".to_vec(),
                )
            }
            "/containers/create?name=web" if !have.load(Ordering::SeqCst) => json(
                404,
                serde_json::json!({"message": "No such image: ghcr.io/me/app:latest"}),
            ),
            "/containers/create?name=web" => json(201, serde_json::json!({"Id": "abc123"})),
            _ => (204, "text/plain", Vec::new()),
        });
        let mut lines = Vec::new();
        let id = run(
            &engine.client,
            &local(&engine),
            &spec("ghcr.io/me/app"),
            |reference| {
                assert_eq!(reference, "ghcr.io/me/app:latest");
                Some("e30".into())
            },
            |line| lines.push(line.to_string()),
        )
        .unwrap();
        assert_eq!(id, "abc123");
        assert!(pulled.load(Ordering::SeqCst));
        assert_eq!(lines, ["1: Pulling from me/app"]);
        assert_eq!(
            engine.requests(),
            [
                "POST /containers/create?name=web",
                "POST /images/create?fromImage=ghcr.io%2Fme%2Fapp&tag=latest",
                "POST /containers/create?name=web",
                "POST /containers/abc123/start"
            ]
        );
        assert_eq!(engine.header(1, "X-Registry-Auth").as_deref(), Some("e30"));
    }

    #[test]
    fn engine_errors_come_back_as_they_are() {
        let engine = FakeEngine::start(|_, path| match path {
            p if p.starts_with("/images/create") => (
                200,
                "application/json",
                b"{\"error\":\"pull access denied for nope\"}\n".to_vec(),
            ),
            "/containers/create?name=web" => json(
                404,
                serde_json::json!({"message": "No such image: nope:latest"}),
            ),
            _ => json(
                409,
                serde_json::json!({"message": "Conflict. The container name \"/web\" is already in use"}),
            ),
        });
        let target = local(&engine);
        let e = run(&engine.client, &target, &spec("nope"), |_| None, |_| {}).unwrap_err();
        assert_eq!(e, "pull access denied for nope");
        let e = run(
            &engine.client,
            &target,
            &RunSpec {
                name: "other".into(),
                ..spec("nginx")
            },
            |_| None,
            |_| {},
        )
        .unwrap_err();
        assert!(e.contains("already in use"), "{e}");
        let requests = engine.requests().len();
        let e = run(
            &engine.client,
            &target,
            &RunSpec {
                env: vec!["NOPE".into()],
                ..spec("nginx")
            },
            |_| None,
            |_| {},
        )
        .unwrap_err();
        assert!(e.contains("KEY=VALUE"), "{e}");
        assert_eq!(engine.requests().len(), requests, "nothing sent");
    }
}

//! Image names: `alpine`, `nginx:1.27`, `ghcr.io/owner/app@sha256:…`.

use crate::{Error, ErrorKind, Result};

const DOCKER_HUB: &str = "docker.io";
/// Docker Hub's older name, which Docker also accepts for it.
const LEGACY_DOCKER_HUB: &str = "index.docker.io";

/// A parsed image name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub registry: String,
    pub repository: String,
    pub tag: Option<String>,
    pub digest: Option<String>,
}

impl Reference {
    /// Parse an image name the way `docker pull` does.
    pub fn parse(s: &str) -> Result<Reference> {
        Self::parse_with_path_check(s, is_path_component)
    }

    /// Docker-format archives may contain tags written before stricter validation.
    pub(crate) fn parse_archive_tag(s: &str) -> Result<Reference> {
        Self::parse_with_path_check(s, is_legacy_path_component)
    }

    fn parse_with_path_check(
        s: &str,
        valid_path_component: impl Fn(&str) -> bool,
    ) -> Result<Reference> {
        let invalid = |why: &str| {
            Error::new(
                ErrorKind::InvalidInput,
                format!("invalid image name {s:?}"),
                why,
                "use a name like alpine, nginx:1.27 or ghcr.io/owner/app:tag",
            )
        };
        if s.is_empty() || s.chars().any(char::is_whitespace) {
            return Err(invalid("the name is empty or contains spaces"));
        }

        let (rest, digest) = match s.split_once('@') {
            Some((rest, d)) => {
                if !is_digest(d) {
                    return Err(invalid(
                        "a digest must be sha256: followed by 64 lowercase hex characters",
                    ));
                }
                (rest, Some(d.to_string()))
            }
            None => (s, None),
        };

        let last_slash = rest.rfind('/');
        let tag_at = rest
            .rfind(':')
            .filter(|&i| last_slash.is_none_or(|j| i > j));
        let (name, tag) = match tag_at {
            Some(i) => (&rest[..i], Some(&rest[i + 1..])),
            None => (rest, None),
        };
        if let Some(t) = tag {
            if !is_tag(t) {
                return Err(invalid(
                    "a tag uses letters, digits, '_', '.' and '-', at most 128 characters",
                ));
            }
        }

        let (registry, repository) = match name.split_once('/') {
            Some((LEGACY_DOCKER_HUB, remainder)) => (DOCKER_HUB.to_string(), remainder.to_string()),
            Some((first, remainder))
                if first.contains('.') || first.contains(':') || first == "localhost" =>
            {
                (first.to_string(), remainder.to_string())
            }
            _ => (DOCKER_HUB.to_string(), name.to_string()),
        };
        let repository = if registry == DOCKER_HUB && !repository.contains('/') {
            format!("library/{repository}")
        } else {
            repository
        };
        if !repository.split('/').all(valid_path_component) {
            return Err(invalid(
                "a repository uses lowercase letters, digits and the separators '.', '_', '-' and '/'",
            ));
        }

        let tag = match (tag, &digest) {
            (Some(t), _) => Some(t.to_string()),
            (None, None) => Some("latest".to_string()),
            (None, Some(_)) => None,
        };
        Ok(Reference {
            registry,
            repository,
            tag,
            digest,
        })
    }

    /// The full name: `docker.io/library/alpine:latest` or `…@sha256:…`.
    pub fn name(&self) -> String {
        match (&self.digest, &self.tag) {
            (Some(d), _) => format!("{}/{}@{d}", self.registry, self.repository),
            (None, Some(t)) => format!("{}/{}:{t}", self.registry, self.repository),
            (None, None) => format!("{}/{}", self.registry, self.repository),
        }
    }

    /// What to ask the registry for: the digest if there is one, else the tag.
    pub fn reference(&self) -> &str {
        self.digest
            .as_deref()
            .or(self.tag.as_deref())
            .unwrap_or("latest")
    }

    /// The names an earlier podbag stored for this Docker Hub image when it was written with
    /// `index.docker.io/`, before that host meant `docker.io`: for an official image with and
    /// without `library/`. `library/org/team` is no official image, and `org/team` another one.
    /// None for other registries.
    fn legacy_names(&self) -> Vec<String> {
        if self.registry != DOCKER_HUB {
            return Vec::new();
        }
        let mut repositories = vec![self.repository.as_str()];
        repositories.extend(official(&self.repository));
        repositories
            .into_iter()
            .map(|repository| self.legacy_name(repository))
            .collect()
    }

    fn legacy_name(&self, repository: &str) -> String {
        Reference {
            registry: LEGACY_DOCKER_HUB.to_string(),
            repository: repository.to_string(),
            ..self.clone()
        }
        .name()
    }

    /// The host that serves the registry API.
    pub fn api_host(&self) -> &str {
        api_host(&self.registry)
    }

    /// Local registries are reached over plain HTTP, like Docker does.
    pub fn insecure(&self) -> bool {
        is_insecure(&self.registry)
    }
}

/// The host that serves a registry's API: Docker Hub's is `registry-1.docker.io`.
pub fn api_host(registry: &str) -> &str {
    if registry == DOCKER_HUB {
        "registry-1.docker.io"
    } else {
        registry
    }
}

/// Whether a registry is local (`localhost`, `127.0.0.1`, `::1`, any port), and so reached
/// over plain HTTP, like Docker does.
pub fn is_insecure(registry: &str) -> bool {
    let host = match registry.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => registry.split(':').next().unwrap_or(""),
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// `sha256:` followed by 64 lowercase hex characters.
pub fn is_digest(s: &str) -> bool {
    s.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

fn is_tag(t: &str) -> bool {
    let mut chars = t.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    first_ok
        && t.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// A path component is lowercase alphanumeric runs joined by one separator each, as in the
/// distribution reference grammar: a single `.`, one or two `_`, or any number of `-`.
fn is_path_component(c: &str) -> bool {
    let alnum = |ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit();
    if !(c.starts_with(alnum) && c.ends_with(alnum)) {
        return false;
    }
    let mut run: Option<(char, usize)> = None;
    for ch in c.chars() {
        if alnum(ch) {
            run = None;
            continue;
        }
        run = match (run, ch) {
            (None, '.' | '_' | '-') => Some((ch, 1)),
            (Some((sep, n)), _) if sep == ch => Some((sep, n + 1)),
            _ => return false,
        };
        match run {
            Some(('.', n)) if n > 1 => return false,
            Some(('_', n)) if n > 2 => return false,
            _ => {}
        }
    }
    true
}

fn is_legacy_path_component(component: &str) -> bool {
    let alnum = |ch: char| ch.is_ascii_lowercase() || ch.is_ascii_digit();
    component.starts_with(alnum)
        && component.ends_with(alnum)
        && component
            .chars()
            .all(|ch| alnum(ch) || matches!(ch, '.' | '_' | '-'))
        && !component.contains("..")
}

/// `library/alpine` → `alpine`; `None` for a repository that is no official image.
fn official(repository: &str) -> Option<&str> {
    repository
        .strip_prefix("library/")
        .filter(|name| !name.contains('/'))
}

/// The name an earlier podbag stored for `written` when it starts with `index.docker.io/`:
/// that host with the repository as written. `None` for any other name.
pub(crate) fn legacy_name(written: &str) -> Option<String> {
    let path = written.strip_prefix(LEGACY_DOCKER_HUB)?.strip_prefix('/')?;
    // An archive of an earlier podbag may hold names the strict check refuses.
    let reference = Reference::parse_archive_tag(written).ok()?;
    let repository = match official(&reference.repository) {
        Some(name) if !path.starts_with("library/") => name,
        _ => &reference.repository,
    };
    Some(reference.legacy_name(repository))
}

/// The names the store may hold for `written`, the best one first. A store of an earlier
/// podbag can have different images under `index.docker.io/alpine:3` and
/// `docker.io/library/alpine:3`: the name as it was written then comes first, so nobody
/// gets, or removes, the other one.
pub(crate) fn stored_names(written: &str) -> Result<Vec<String>> {
    let reference = Reference::parse(written)?;
    let mut names: Vec<String> = legacy_name(written).into_iter().collect();
    names.push(reference.name());
    for name in reference.legacy_names() {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// The short form of a full name, as Docker shows it: `docker.io/library/alpine:3` →
/// `alpine:3`. It always means the same image, so `docker.io/library/org/team` keeps its
/// `library/`, and a Docker Hub repository like `docker.io/my.org/app` its host.
pub(crate) fn familiar(full: &str) -> &str {
    let Some(path) = full
        .strip_prefix(DOCKER_HUB)
        .and_then(|rest| rest.strip_prefix('/'))
    else {
        return full;
    };
    if let Some(name) = official(path) {
        return name;
    }
    match path.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => full,
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    #[test]
    fn parses_like_docker() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let cases = [
            (
                "alpine",
                "docker.io/library/alpine:latest".to_string(),
                false,
            ),
            (
                "nginx:1.27-alpine",
                "docker.io/library/nginx:1.27-alpine".to_string(),
                false,
            ),
            (
                "bitnami/redis",
                "docker.io/bitnami/redis:latest".to_string(),
                false,
            ),
            (
                "ghcr.io/owner/app:v1",
                "ghcr.io/owner/app:v1".to_string(),
                false,
            ),
            (
                "localhost:5000/app",
                "localhost:5000/app:latest".to_string(),
                true,
            ),
            (
                "127.0.0.1:8080/a/b:t",
                "127.0.0.1:8080/a/b:t".to_string(),
                true,
            ),
            (
                &format!("alpine@{digest}"),
                format!("docker.io/library/alpine@{digest}"),
                false,
            ),
        ];
        for (input, name, insecure) in cases {
            let r = Reference::parse(input).unwrap();
            assert_eq!(r.name(), name, "{input}");
            assert_eq!(r.insecure(), insecure, "{input}");
        }
        let r = Reference::parse(&format!("alpine@{digest}")).unwrap();
        assert_eq!(r.reference(), digest);
        assert_eq!(Reference::parse("alpine").unwrap().reference(), "latest");
    }

    #[test]
    fn index_docker_io_is_docker_hub() -> Result<()> {
        for input in [
            "alpine:qa",
            "docker.io/library/alpine:qa",
            "index.docker.io/alpine:qa",
            "index.docker.io/library/alpine:qa",
        ] {
            let r = Reference::parse(input)?;
            assert_eq!(r.name(), "docker.io/library/alpine:qa", "{input}");
            assert_eq!(r.api_host(), "registry-1.docker.io", "{input}");
        }
        assert_eq!(
            Reference::parse("index.docker.io/bitnami/redis")?.name(),
            "docker.io/bitnami/redis:latest"
        );
        // Other registries keep their name, also one that ends like Docker Hub's.
        assert_eq!(
            Reference::parse("mirror.index.docker.io/alpine:qa")?.name(),
            "mirror.index.docker.io/alpine:qa"
        );
        assert_eq!(
            Reference::parse("index.docker.io:5000/alpine:qa")?.name(),
            "index.docker.io:5000/alpine:qa"
        );
        Ok(())
    }

    #[test]
    fn legacy_names_spell_docker_hub_as_index_docker_io() -> Result<()> {
        assert_eq!(
            Reference::parse("alpine:qa")?.legacy_names(),
            [
                "index.docker.io/library/alpine:qa",
                "index.docker.io/alpine:qa"
            ]
        );
        assert_eq!(
            Reference::parse("bitnami/redis:7")?.legacy_names(),
            ["index.docker.io/bitnami/redis:7"]
        );
        // Not `org/team`, which is another repository.
        assert_eq!(
            Reference::parse("library/org/team:old")?.legacy_names(),
            ["index.docker.io/library/org/team:old"]
        );
        // The name as written comes first.
        assert_eq!(
            stored_names("index.docker.io/alpine:qa")?,
            [
                "index.docker.io/alpine:qa",
                "docker.io/library/alpine:qa",
                "index.docker.io/library/alpine:qa"
            ]
        );
        assert_eq!(
            stored_names("alpine:qa")?.first().map(String::as_str),
            Some("docker.io/library/alpine:qa")
        );
        for (written, stored) in [
            (
                "index.docker.io/alpine",
                Some("index.docker.io/alpine:latest"),
            ),
            (
                "index.docker.io/library/alpine:qa",
                Some("index.docker.io/library/alpine:qa"),
            ),
            (
                "index.docker.io/org/team:qa",
                Some("index.docker.io/org/team:qa"),
            ),
            ("docker.io/library/alpine:qa", None),
            ("index.docker.io:5000/alpine:qa", None),
        ] {
            assert_eq!(legacy_name(written).as_deref(), stored, "{written}");
        }
        assert!(
            Reference::parse("ghcr.io/owner/app:v1")?
                .legacy_names()
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn the_short_name_means_the_same_image() -> Result<()> {
        for (full, short) in [
            ("docker.io/library/alpine:3", "alpine:3"),
            ("docker.io/org/team:old", "org/team:old"),
            ("docker.io/library/org/team:old", "library/org/team:old"),
            ("docker.io/my.org/app:1", "docker.io/my.org/app:1"),
            ("docker.io/localhost/app:1", "docker.io/localhost/app:1"),
            ("ghcr.io/owner/app:v1", "ghcr.io/owner/app:v1"),
        ] {
            assert_eq!(familiar(full), short);
            assert_eq!(Reference::parse(short)?.name(), full);
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_names() {
        for bad in [
            "",
            "Alpine",
            "alpine:",
            "a@sha256:123",
            "a b",
            "/alpine",
            "alpine//x",
        ] {
            let e = Reference::parse(bad).unwrap_err();
            assert_eq!(e.kind, ErrorKind::InvalidInput, "{bad:?}");
            assert_eq!(e.what, format!("invalid image name {bad:?}"));
        }
    }

    #[test]
    fn path_component_separators_follow_the_reference_grammar() {
        for good in [
            "qa_one",
            "qa__one",
            "qa.one",
            "qa-one",
            "qa---one",
            "a_b.c-d__e",
            "ghcr.io/my__org/my_app",
        ] {
            assert!(Reference::parse(good).is_ok(), "{good:?} should parse");
        }
        for bad in [
            "qa___one",
            "qa____one",
            "docker.io/library/qa___one",
            "qa..one",
            "qa_.one",
            "qa._one",
            "qa-_one",
            "qa_-one",
            "_qa",
            "qa_",
            "-qa",
            "qa.",
        ] {
            let e = Reference::parse(bad).unwrap_err();
            assert_eq!(e.kind, ErrorKind::InvalidInput, "{bad:?}");
        }
    }

    #[test]
    fn tag_of_128_ascii_letters_is_accepted() {
        let tag = "a".repeat(128);
        let r = Reference::parse(&format!("alpine:{tag}")).unwrap();
        assert_eq!(r.tag.as_deref(), Some(tag.as_str()));
        assert_eq!(r.name(), format!("docker.io/library/alpine:{tag}"));
    }

    #[test]
    fn tag_of_129_ascii_letters_is_rejected() {
        let too_long = "a".repeat(129);
        let e = Reference::parse(&format!("alpine:{too_long}")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput, "{too_long:?}");
    }

    #[test]
    fn api_host_of_docker_hub() {
        assert_eq!(
            Reference::parse("alpine").unwrap().api_host(),
            "registry-1.docker.io"
        );
        assert_eq!(Reference::parse("ghcr.io/x").unwrap().api_host(), "ghcr.io");
    }
}

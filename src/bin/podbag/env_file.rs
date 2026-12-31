use podbag::{Error, ErrorKind, Result};
use std::path::PathBuf;

#[cfg(any(target_os = "macos", windows, test))]
const PART_SIZE: usize = 16 * 1024;

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
fn part_name(index: usize) -> String {
    format!("PODBAG_FRONTEND_ENV_FILE_{index}")
}

/// Send bounded pieces because the Linux guest limits each environment string
/// separately. Keep the entries out of argv and never split a UTF-8 character.
#[cfg(any(target_os = "macos", windows, test))]
pub fn pack(entries: &[(String, String)]) -> Result<Vec<(String, String)>> {
    let json = serde_json::to_string(entries).map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot forward environment file entries",
            "the entries could not be encoded",
            "check the environment files",
        )
    })?;
    let mut parts = Vec::new();
    let mut rest = json.as_str();
    while !rest.is_empty() {
        let (part, tail) = rest.split_at(rest.floor_char_boundary(PART_SIZE));
        parts.push((part_name(parts.len()), part.to_owned()));
        rest = tail;
    }
    Ok(parts)
}

/// A nonempty set of parts is one JSON document, even for an empty file.
/// A truncated document must fail to parse instead of reopening a host path.
#[cfg(any(target_os = "linux", test))]
pub fn take_parts(
    mut take: impl FnMut(&str) -> Option<std::ffi::OsString>,
) -> Option<std::ffi::OsString> {
    let mut payload = take(&part_name(0))?;
    let mut index = 1;
    while let Some(part) = take(&part_name(index)) {
        payload.push(part);
        index += 1;
    }
    Some(payload)
}

/// Read files in argument order and keep their entries in line order.
pub fn read(paths: &[PathBuf]) -> Result<Vec<(String, String)>> {
    let mut entries = Vec::new();
    for path in paths {
        let contents = std::fs::read_to_string(path).map_err(|err| {
            Error::io(
                format!("cannot read environment file {}", path.display()),
                &err,
                "pass a readable UTF-8 file to --env-file",
            )
        })?;
        let contents = contents.strip_prefix('\u{feff}').unwrap_or(&contents);
        for (index, line) in contents.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let pair = line.split_once('=').filter(|(key, _)| {
                !key.is_empty() && !key.chars().any(char::is_whitespace) && !line.contains('\0')
            });
            let Some((key, value)) = pair else {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("invalid entry in environment file {}", path.display()),
                    format!("invalid KEY=VALUE entry on line {}", index + 1),
                    "write KEY=VALUE with a nonempty key, no whitespace in the key, and no NUL characters",
                ));
            };
            entries.push((key.to_owned(), value.to_owned()));
        }
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn large_guest_payload_survives_environment_limits() -> TestResult {
        let entries = (0..2_000)
            .map(|i| {
                (
                    format!("KEY_{}", i % 50),
                    format!("{i}-{}", "가".repeat(24)),
                )
            })
            .collect::<Vec<_>>();
        let parts = pack(&entries)?;
        assert!(parts.len() > 8);
        assert!(parts.iter().all(|(_, part)| part.len() <= PART_SIZE));
        #[cfg(target_os = "linux")]
        assert!(
            std::process::Command::new("/bin/true")
                .env_clear()
                .envs(parts.iter().cloned())
                .status()?
                .success()
        );
        let mut vars = parts
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();
        let payload =
            take_parts(|key| vars.remove(key).map(Into::into)).ok_or("missing entries")?;
        assert!(vars.is_empty());
        let decoded: Vec<(String, String)> = serde_json::from_slice(payload.as_encoded_bytes())?;
        assert_eq!(decoded, entries);
        Ok(())
    }

    #[test]
    fn empty_and_truncated_guest_payloads_are_distinct() -> TestResult {
        assert_eq!(take_parts(|_| None), None);
        assert_eq!(pack(&[])?, [(part_name(0), "[]".into())]);
        let mut parts = pack(&[("A".into(), "x".repeat(PART_SIZE * 2))])?
            .into_iter()
            .collect::<std::collections::HashMap<_, _>>();
        parts.remove(&part_name(1));
        let truncated =
            take_parts(|key| parts.remove(key).map(Into::into)).ok_or("missing first part")?;
        assert!(
            serde_json::from_slice::<Vec<(String, String)>>(truncated.as_encoded_bytes()).is_err()
        );
        Ok(())
    }

    #[test]
    fn reads_files_in_order_and_preserves_values() -> TestResult {
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first file.env");
        let second = dir.path().join("second.env");
        std::fs::write(
            &first,
            "# comment\r\n  # indented comment\r\n \t\r\nMODE=dev\r\nVALUE= Grüße = hello # literal \r\nEMPTY=\r\n",
        )?;
        std::fs::write(&second, "\u{feff}MODE=prod")?;

        assert_eq!(
            read(&[first, second])?,
            [
                ("MODE".into(), "dev".into()),
                ("VALUE".into(), " Grüße = hello # literal ".into()),
                ("EMPTY".into(), "".into()),
                ("MODE".into(), "prod".into()),
            ]
        );
        Ok(())
    }

    #[test]
    fn reports_path_and_line_for_invalid_entries() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("invalid.env");
        for invalid in [
            "PRIVATE_VALUE",
            "=PRIVATE_VALUE",
            "BAD KEY=PRIVATE_VALUE",
            "KEY=PRIVATE_VALUE\0",
        ] {
            std::fs::write(&path, format!("# comment\nVALID=ok\n{invalid}\n"))?;
            let error = read(std::slice::from_ref(&path))
                .err()
                .ok_or("expected an environment file error")?
                .to_string();
            assert!(error.contains("invalid.env"), "{error}");
            assert!(error.contains("line 3"), "{error}");
            assert!(!error.contains("PRIVATE_VALUE"), "{error}");
        }
        Ok(())
    }

    #[test]
    fn reports_path_for_missing_or_non_utf8_files() -> TestResult {
        let dir = tempfile::tempdir()?;
        let missing = dir.path().join("missing.env");
        let invalid = dir.path().join("non-utf8.env");
        std::fs::write(&invalid, b"KEY=\xff")?;

        for path in [missing, invalid] {
            let error = read(std::slice::from_ref(&path))
                .err()
                .ok_or("expected an environment file error")?
                .to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
        Ok(())
    }
}

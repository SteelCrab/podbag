use podbag::{Error, ErrorKind, Result};
use std::path::PathBuf;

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

    #[test]
    fn reads_files_in_order_and_preserves_values() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first file.env");
        let second = dir.path().join("second.env");
        std::fs::write(
            &first,
            "# comment\r\n  # indented comment\r\n \t\r\nMODE=dev\r\nVALUE= Grüße = hello # literal \r\nEMPTY=\r\n",
        )
        .unwrap();
        std::fs::write(&second, "\u{feff}MODE=prod").unwrap();

        assert_eq!(
            read(&[first, second]).unwrap(),
            [
                ("MODE".into(), "dev".into()),
                ("VALUE".into(), " Grüße = hello # literal ".into()),
                ("EMPTY".into(), "".into()),
                ("MODE".into(), "prod".into()),
            ]
        );
    }

    #[test]
    fn reports_path_and_line_for_invalid_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("invalid.env");
        for invalid in [
            "PRIVATE_VALUE",
            "=PRIVATE_VALUE",
            "BAD KEY=PRIVATE_VALUE",
            "KEY=PRIVATE_VALUE\0",
        ] {
            std::fs::write(&path, format!("# comment\nVALID=ok\n{invalid}\n")).unwrap();
            let error = read(std::slice::from_ref(&path)).unwrap_err().to_string();
            assert!(error.contains("invalid.env"), "{error}");
            assert!(error.contains("line 3"), "{error}");
            assert!(!error.contains("PRIVATE_VALUE"), "{error}");
        }
    }

    #[test]
    fn reports_path_for_missing_or_non_utf8_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.env");
        let invalid = dir.path().join("non-utf8.env");
        std::fs::write(&invalid, b"KEY=\xff").unwrap();

        for path in [missing, invalid] {
            let error = read(std::slice::from_ref(&path)).unwrap_err().to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
    }
}

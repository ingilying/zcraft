//! Minecraft EULA confirmation (`eula.txt`), mirroring the vanilla dedicated server flow.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Default file name checked in the server working directory.
pub const EULA_FILE_NAME: &str = "eula.txt";
/// Official Minecraft EULA link written into the generated template.
pub const EULA_URL: &str = "https://aka.ms/MinecraftEULA";

#[derive(Debug, Error)]
pub enum EulaError {
    #[error("failed to access {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "You need to agree to the EULA in order to run the server. Go to {} for more info.",
        path.display()
    )]
    NotAccepted { path: PathBuf },
}

/// Ensures `eula.txt` exists and records `eula=true`.
///
/// A missing file is created with the vanilla-style `eula=false` template. Returns
/// [`EulaError::NotAccepted`] when the file is missing or does not agree to the EULA.
pub fn check_eula(path: &Path) -> Result<(), EulaError> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            if eula_accepted(&contents) {
                Ok(())
            } else {
                Err(EulaError::NotAccepted {
                    path: path.to_owned(),
                })
            }
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            let template = format!(
                "#By changing the setting below to TRUE you are indicating your agreement to our EULA ({EULA_URL}).\neula=false\n"
            );
            fs::write(path, template).map_err(|source| EulaError::Io {
                path: path.to_owned(),
                source,
            })?;
            Err(EulaError::NotAccepted {
                path: path.to_owned(),
            })
        }
        Err(source) => Err(EulaError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn eula_accepted(contents: &str) -> bool {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with('!'))
        .filter_map(|line| line.split_once('=').or_else(|| line.split_once(':')))
        .any(|(key, value)| {
            key.trim().eq_ignore_ascii_case("eula") && value.trim().eq_ignore_ascii_case("true")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "zcraft_eula_{tag}_{}.txt",
            uuid::Uuid::new_v4().simple()
        ))
    }

    #[test]
    fn missing_file_is_created_with_template_and_rejected() {
        let path = temp_path("missing");
        let err = check_eula(&path).unwrap_err();
        assert!(matches!(err, EulaError::NotAccepted { .. }));
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.contains(EULA_URL));
        assert!(contents.contains("eula=false"));
        // Second call must still reject, now from the written file.
        assert!(matches!(
            check_eula(&path).unwrap_err(),
            EulaError::NotAccepted { .. }
        ));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn explicit_true_is_accepted() {
        let path = temp_path("true");
        fs::write(&path, "# comment\neula=true\n").unwrap();
        assert!(check_eula(&path).is_ok());
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn accepts_case_insensitive_property_forms() {
        for body in [
            "eula=TRUE",
            "  eula = True  ",
            "EULA=true",
            "! comment\neula:true",
        ] {
            let path = temp_path("forms");
            fs::write(&path, body).unwrap();
            assert!(check_eula(&path).is_ok(), "body should pass: {body:?}");
            let _ = fs::remove_file(&path);
        }
    }

    #[test]
    fn false_or_malformed_is_rejected() {
        for body in ["eula=false", "eula=maybe", "# eula=true", "other=true"] {
            let path = temp_path("reject");
            fs::write(&path, body).unwrap();
            assert!(
                matches!(
                    check_eula(&path).unwrap_err(),
                    EulaError::NotAccepted { .. }
                ),
                "body should fail: {body:?}"
            );
            let _ = fs::remove_file(&path);
        }
    }
}

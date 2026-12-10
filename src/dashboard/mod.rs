//! Operations shared by the terminal and desktop dashboards.
pub use crate::upgrade::desktop as app_update;
pub mod builders;
pub mod cli;
pub mod cluster_migration;
pub mod extensions;
pub mod folders;
pub mod image_analysis;
pub mod kubernetes;
pub mod lab;
pub mod local_kubernetes;
pub mod model_runner;
pub mod run;
pub mod shell;
pub mod system_tray;
pub mod terminal_cli;
pub mod training;
pub mod tutorial;

use crate::client::{Choice, ImageSummary, Target};
use std::collections::BTreeMap;
use std::path::Path;

/// Running local engine presets, with socket aliases shown only once.
pub fn local_engines(podbag: &Path) -> Vec<Target> {
    let mut engines: Vec<Target> = Vec::new();
    for choice in [Choice::Podbag, Choice::Podman, Choice::Kiri, Choice::Docker] {
        #[cfg(target_os = "macos")]
        if choice == Choice::Podbag && crate::macos::cli::vm_status().ok() != Some("running") {
            continue;
        }
        #[cfg(windows)]
        if choice == Choice::Podbag
            && cli::vm_status(podbag)
                .ok()
                .is_none_or(|state| state["state"] != "running")
        {
            continue;
        }
        if let Ok(target) = Target::find(Some(&choice), podbag)
            && !engines
                .iter()
                .any(|t| t.endpoint.same_target(&target.endpoint))
            && target.endpoint.listening()
        {
            engines.push(target);
        }
    }
    engines
}

#[derive(serde::Serialize)]
pub struct ImportableImage {
    pub tag: String,
    pub size: i64,
    pub present: bool,
}

/// The tagged images offered by the import picker, in tag order.
pub fn importable_images(
    source: &crate::client::Client,
    destination: &crate::client::Client,
) -> crate::client::Result<Vec<ImportableImage>> {
    let images = source.images()?;
    let present: std::collections::HashSet<_> = destination
        .images()?
        .into_iter()
        .flat_map(|image| image.repo_tags)
        .collect();
    Ok(tagged_image_sizes(images)
        .into_iter()
        .map(|(tag, size)| ImportableImage {
            present: present.contains(&tag),
            tag,
            size,
        })
        .collect())
}

/// Each importable tag and its image size, in tag order.
pub fn tagged_image_sizes(images: Vec<ImageSummary>) -> BTreeMap<String, i64> {
    let mut tags = BTreeMap::new();
    for image in images {
        for tag in image.repo_tags {
            if !tag.is_empty() && tag != "<none>:<none>" {
                tags.insert(tag, image.size);
            }
        }
    }
    tags
}

/// Lowercase, without accents and in compatibility forms (as NFKD folds them).
pub fn fold_search(text: &str) -> String {
    use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
    text.nfkd()
        .filter(|c| !is_combining_mark(*c))
        .collect::<String>()
        .to_lowercase()
        .trim()
        .to_string()
}

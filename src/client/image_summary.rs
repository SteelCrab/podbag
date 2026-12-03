//! Repository references and disk space reported for an image.
use super::{CompressionSizes, ImageSummary, short_id, split_tag};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub struct ImageVersions<'a> {
    pub tags: BTreeSet<&'a str>,
    pub digests: BTreeSet<&'a str>,
}

impl ImageSummary {
    /// Repositories matching a lowercase search, with unique tags and digests per name.
    pub fn repositories(&self, query: &str) -> BTreeMap<&str, ImageVersions<'_>> {
        let all = self.id.to_lowercase().contains(query);
        let mut repos = BTreeMap::<_, ImageVersions>::new();
        for reference in self.repo_tags.iter().chain(&self.repo_digests) {
            if reference.is_empty() || reference.starts_with("<none>") {
                continue;
            }
            if !all && !reference.to_lowercase().contains(query) {
                continue;
            }
            if let Some((name, digest)) = reference.split_once('@') {
                repos.entry(name).or_default().digests.insert(digest);
            } else {
                let (name, tag) = split_tag(reference);
                let versions = repos.entry(name).or_default();
                if let Some(tag) = tag {
                    versions.tags.insert(tag);
                }
            }
        }
        if repos.is_empty() {
            repos.entry(short_id(&self.id)).or_default();
        }
        repos
    }
}

impl CompressionSizes {
    /// Stored bytes, original bytes and the percentage saved, if the original size is known.
    pub fn saved(self) -> Option<(u64, u64, u64)> {
        if self.original_size == 0 {
            return None;
        }
        let ratio = self.size as f64 / self.original_size as f64;
        let percent = ((1. - ratio) * 100.).round().max(0.) as u64;
        Some((self.size, self.original_size, percent))
    }
}

//! Repository names and version badges inside one image's table row.

use podbag_desktop_core::ImageSummary;
use podbag_ui::{Rect, TextStyle, ui::Ui};

struct RepositoryLine {
    name: String,
    top: f32,
    digests: Vec<String>,
}

struct Badge {
    tag: String,
    rect: Rect,
}

pub(crate) struct ImageRow {
    pub height: f32,
    references: usize,
    names: Vec<RepositoryLine>,
    badges: Vec<Badge>,
}

const LINE: f32 = 24.;
const PAD: f32 = 10.;

fn tag_style() -> TextStyle {
    TextStyle::new(12.).mono().line_height(16.)
}

impl ImageRow {
    fn layout(
        image: &ImageSummary,
        query: &str,
        width: f32,
        mut measure: impl FnMut(&str) -> f32,
    ) -> Self {
        let mut row = Self {
            height: PAD,
            references: 0,
            names: Vec::new(),
            badges: Vec::new(),
        };
        for (name, versions) in image.repositories(query) {
            row.references += if versions.tags.is_empty() {
                versions
                    .digests
                    .len()
                    .max(usize::from(image.repo_tags.iter().any(|t| t == name)))
            } else {
                versions.tags.len()
            };
            let top = row.height;
            let mut x = 0.;
            let mut y = top;
            let mut digests = Vec::new();
            if versions.tags.is_empty() {
                digests.extend(versions.digests.into_iter().map(str::to_owned));
                row.badges.push(Badge {
                    tag: String::new(),
                    rect: Rect::new(0., y, width, LINE),
                });
            } else {
                for tag in versions.tags {
                    let w = (measure(tag) + 12.).min(width);
                    if x > 0. && x + w > width {
                        x = 0.;
                        y += LINE;
                    }
                    row.badges.push(Badge {
                        tag: tag.into(),
                        rect: Rect::new(x, y + 2., w, LINE - 4.),
                    });
                    x += w + 4.;
                }
            }
            row.height = (y + LINE).max(top + LINE + digests.len() as f32 * 18.);
            row.names.push(RepositoryLine {
                name: name.into(),
                top,
                digests,
            });
        }
        row.height += PAD;
        row
    }

    pub fn paint_names(&self, ui: &mut Ui, cell: Rect) {
        for line in &self.names {
            let name = Rect::new(cell.x, cell.y + line.top, cell.w, LINE);
            ui.label(name, &line.name, ui.style().weight(600), ui.theme.ink);
            for (i, digest) in line.digests.iter().enumerate() {
                let rect = Rect::new(cell.x, name.bottom() + i as f32 * 18., cell.w, 18.);
                ui.label(rect, digest, tag_style(), ui.theme.ink2);
            }
        }
    }

    pub fn paint_tags(&self, ui: &mut Ui, cell: Rect) {
        for badge in &self.badges {
            let r = badge.rect;
            let rect = Rect::new(cell.x + r.x, cell.y + r.y, r.w, r.h);
            if badge.tag.is_empty() {
                ui.label(rect, "—", tag_style(), ui.theme.muted);
            } else {
                ui.p.rounded(rect, 4., ui.theme.gray_soft);
                ui.label(
                    rect.inset(6., 0., 6., 0.),
                    &badge.tag,
                    tag_style(),
                    ui.theme.ink,
                );
            }
        }
    }
}

/// Refreshing the engine lists clears this cache. Resizing or filtering reflows the badges.
#[derive(Default)]
pub(crate) struct ImageRows {
    key: Option<(f32, String)>,
    pub rows: Vec<ImageRow>,
    pub references: usize,
}

impl ImageRows {
    pub fn prepare(
        &mut self,
        ui: &mut Ui,
        images: &[ImageSummary],
        shown: &[usize],
        q: &str,
        width: f32,
    ) -> bool {
        let query = q.trim().to_lowercase();
        if self
            .key
            .as_ref()
            .is_some_and(|(w, q)| *w == width && q == &query)
        {
            return false;
        }
        self.rows = shown
            .iter()
            .map(|&i| {
                ImageRow::layout(&images[i], &query, width, |s| {
                    ui.p.layout(s, tag_style(), None).width
                })
            })
            .collect();
        self.references = self.rows.iter().map(|r| r.references).sum();
        self.key = Some((width, query));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_share_metadata_and_tags_wrap_under_their_repository() {
        let image = ImageSummary {
            repo_tags: [
                "registry:5000/team/site:2",
                "site:1",
                "site:stable",
                "site:1",
            ]
            .map(String::from)
            .into(),
            repo_digests: vec!["site@sha256:abc".into(), "kindest/node@sha256:def".into()],
            ..Default::default()
        };
        let row = ImageRow::layout(&image, "", 45., |tag| tag.len() as f32 * 8.);
        assert_eq!(
            row.names
                .iter()
                .map(|line| line.name.as_str())
                .collect::<Vec<_>>(),
            ["kindest/node", "registry:5000/team/site", "site"]
        );
        assert_eq!(row.references, 4);
        assert_eq!(row.names[0].digests, ["sha256:def"]);
        assert!(row.names[2].digests.is_empty());
        assert_eq!(
            row.badges
                .iter()
                .map(|b| b.tag.as_str())
                .collect::<Vec<_>>(),
            ["", "2", "1", "stable"]
        );
        assert!(row.badges[3].rect.y > row.badges[2].rect.y);
        assert_eq!(row.badges[3].rect.x, 0.);
        assert!(row.height > row.badges[3].rect.bottom());
        let filtered = ImageRow::layout(&image, "site:stable", 130., |_| 15.);
        assert_eq!((filtered.names.len(), filtered.badges.len()), (1, 1));
        assert_eq!(filtered.badges[0].tag, "stable");
        assert_eq!(filtered.height, 44.);
    }
}

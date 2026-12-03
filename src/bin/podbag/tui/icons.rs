//! The four desktop resource symbols and the official bulk-bag silhouette, in one alpha atlas.
//! Graphics terminals draw images. Text terminals draw pixel-fitted silhouettes with quadrant blocks.
use super::app::{App, Mode};
use image::{DynamicImage, GrayImage, Rgba, RgbaImage, imageops};
use podbag::client::Kind;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier},
};
use ratatui_image::{
    Image, Resize,
    picker::{Picker, ProtocolType},
    protocol::Protocol,
};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::OnceLock,
};

pub(super) const RESOURCE_WIDTH: u16 = 8;
pub(super) const RESOURCE_HEIGHT: u16 = 4;
pub(super) const BAG_WIDTH: u16 = 16;
pub(super) const BAG_HEIGHT: u16 = 8;

struct Artwork {
    alpha: GrayImage,
    cells: GrayImage,
}

// At four cells high, snap seams, platter edges and node connectors to the pixel grid.
// Each pair of bits is one cell wide. Each pair of rows is one cell high.
const RESOURCE_PIXELS: [[u16; 8]; 4] = [
    [
        // Corrugated freight container
        0b0001111111111100,
        0b0011000000000110,
        0b0111111111111111,
        0b0110010010010011,
        0b0110010010010011,
        0b0110010010010011,
        0b0111111111111111,
        0b0011000000000110,
    ],
    [
        // A stack of three image layers
        0b0000111111111110,
        0b0001111111111100,
        0b0000000000000000,
        0b0001111111111100,
        0b0011111111111000,
        0b0000000000000000,
        0b0011111111111000,
        0b0111111111110000,
    ],
    [
        // Storage cylinder
        0b0001111111111000,
        0b0110000000000110,
        0b0111111111111110,
        0b0110000000000110,
        0b0111111111111110,
        0b0110000000000110,
        0b0110000000000110,
        0b0001111111111000,
    ],
    [
        // Three network nodes joined by a bus
        0b0000011111100000,
        0b0000011001100000,
        0b0000011111100000,
        0b0000000110000000,
        0b0001111111111000,
        0b0111111001111110,
        0b0110011001100110,
        0b0111111001111110,
    ],
];

fn artwork() -> &'static [Artwork; 5] {
    static ART: OnceLock<[Artwork; 5]> = OnceLock::new();
    ART.get_or_init(|| {
        let atlas = image::load_from_memory(include_bytes!("assets/icons.png"))
            .expect("embedded terminal icon atlas")
            .into_rgba8();
        let side = atlas.height();
        std::array::from_fn(|i| {
            let alpha = GrayImage::from_fn(side, side, |x, y| {
                image::Luma([atlas.get_pixel(i as u32 * side + x, y)[3]])
            });
            let cells = if let Some(rows) = RESOURCE_PIXELS.get(i) {
                GrayImage::from_fn(16, 8, |x, y| {
                    let set = rows[y as usize] & (0x8000 >> x) != 0;
                    image::Luma([if set { 255 } else { 0 }])
                })
            } else {
                imageops::resize(
                    &alpha,
                    u32::from(BAG_WIDTH) * 2,
                    u32::from(BAG_HEIGHT) * 2,
                    imageops::FilterType::Lanczos3,
                )
            };
            Artwork { alpha, cells }
        })
    })
}

pub(super) struct Graphics {
    picker: Picker,
    cache: HashMap<(usize, Color, Color), Protocol>,
}

impl Graphics {
    pub fn detect() -> Option<Self> {
        // Do not negotiate graphics through a multiplexer or alter its passthrough setting.
        if std::env::var_os("TMUX").is_some()
            || std::env::var_os("STY").is_some()
            || std::env::var("TERM_PROGRAM").is_ok_and(|v| v == "tmux")
            || std::env::var("TERM")
                .is_ok_and(|v| v.starts_with("tmux") || v.starts_with("screen") || v == "dumb")
            || std::env::var_os("NO_COLOR").is_some_and(|s| !s.is_empty())
        {
            return None;
        }
        let picker = Picker::from_query_stdio().ok()?;
        (picker.protocol_type() != ProtocolType::Halfblocks).then(|| Self {
            picker,
            cache: HashMap::new(),
        })
    }

    fn image(
        &mut self,
        id: usize,
        width: u16,
        height: u16,
        ink: Color,
        paper: Color,
    ) -> Option<&Protocol> {
        let slot = match self.cache.entry((id, ink, paper)) {
            Entry::Occupied(slot) => return Some(slot.into_mut()),
            Entry::Vacant(slot) => slot,
        };
        let alpha = &artwork()[id].alpha;
        let Color::Rgb(r, g, b) = ink else {
            return None;
        };
        let image = RgbaImage::from_fn(alpha.width(), alpha.height(), |x, y| {
            Rgba([r, g, b, alpha.get_pixel(x, y)[0]])
        });
        self.picker.set_background_color(match paper {
            Color::Rgb(r, g, b) => Some([r, g, b, 255]),
            _ => None,
        });
        let protocol = self
            .picker
            .new_protocol(
                DynamicImage::ImageRgba8(image),
                (width, height).into(),
                Resize::Fit(Some(imageops::FilterType::Lanczos3)),
            )
            .ok()?;
        Some(slot.insert(protocol))
    }
}

pub(super) fn resource(
    f: &mut Frame,
    app: &mut App,
    area: Rect,
    kind: Kind,
    ink: Color,
    paper: Color,
) {
    let id = match kind {
        Kind::Containers => 0,
        Kind::Images => 1,
        Kind::Volumes => 2,
        Kind::Networks => 3,
    };
    draw(f, app, area, id, ink, paper);
}

pub(super) fn bag(f: &mut Frame, app: &mut App, area: Rect, ink: Color, paper: Color) {
    draw(f, app, area, 4, ink, paper);
}

fn draw(f: &mut Frame, app: &mut App, area: Rect, id: usize, ink: Color, paper: Color) {
    let cells = &artwork()[id].cells;
    let width = (cells.width() / 2) as u16;
    let height = (cells.height() / 2) as u16;
    if area.width < width || area.height < height {
        return;
    }
    let center = |w, h| {
        Rect::new(
            area.x + (area.width - w) / 2,
            area.y + (area.height - h) / 2,
            w,
            h,
        )
    };
    // A popup can overlap an icon. Text cells under it can be clipped individually.
    if matches!(app.mode, Mode::List | Mode::Search | Mode::Text { .. })
        && let Some(protocol) = app
            .graphics
            .as_mut()
            .and_then(|g| g.image(id, width, height, ink, paper))
    {
        let size = protocol.size();
        if size.width <= area.width && size.height <= area.height {
            f.render_widget(Image::new(protocol), center(size.width, size.height));
            return;
        }
    }
    draw_cells(f.buffer_mut(), center(width, height), cells, ink, paper);
}

fn shade(ink: Color, paper: Color, level: u32) -> Color {
    if let (Color::Rgb(r, g, b), Color::Rgb(pr, pg, pb)) = (ink, paper) {
        let mix = |i: u8, p: u8| {
            ((u32::from(i) * level + u32::from(p) * (255 - level) + 127) / 255) as u8
        };
        Color::Rgb(mix(r, pr), mix(g, pg), mix(b, pb))
    } else if level >= 128 {
        ink
    } else {
        paper
    }
}

fn draw_cells(buf: &mut Buffer, area: Rect, mask: &GrayImage, ink: Color, paper: Color) {
    // The four bits select top left, top right, bottom left and bottom right.
    const QUADRANTS: [char; 16] = [
        ' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█',
    ];
    for y in 0..area.height {
        for x in 0..area.width {
            let mut bits = 0usize;
            let mut high = 0;
            let mut low = 0;
            for i in 0..4 {
                let alpha = u32::from(
                    mask.get_pixel(u32::from(x) * 2 + i % 2, u32::from(y) * 2 + i / 2)[0],
                );
                if alpha >= 128 {
                    bits |= 1 << i;
                    high += alpha;
                } else {
                    low += alpha;
                }
            }
            let n = bits.count_ones();
            let cell = &mut buf[(area.x + x, area.y + y)];
            cell.set_char(QUADRANTS[bits])
                .set_fg(shade(ink, paper, high / n.max(1)))
                .set_bg(shade(ink, paper, low / (4 - n).max(1)));
            cell.modifier.remove(Modifier::BOLD);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn all_resource_silhouettes_remain_distinct_without_color() {
        let area = Rect::new(0, 0, RESOURCE_WIDTH, RESOURCE_HEIGHT);
        let mut shapes = HashSet::new();
        for art in &artwork()[..4] {
            let mut buffer = Buffer::empty(area);
            draw_cells(&mut buffer, area, &art.cells, Color::Reset, Color::Reset);
            let silhouette: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
            assert!(!silhouette.trim().is_empty());
            assert!(shapes.insert(silhouette));
        }
    }
}

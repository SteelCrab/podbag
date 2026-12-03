//! The first-launch illustration. The orbit takes four seconds and is painted only
//! while its dialog is visible.

use std::f32::consts::TAU;
use std::sync::OnceLock;
use std::time::Duration;

use podbag_ui::ui::Ui;
use podbag_ui::{Image, ImageData, Rect, rgb};
use zeno::{Fill, Mask, Stroke, Style, Transform};

use crate::{icons::Icon, images};

#[derive(Default)]
pub struct Playback {
    paused_at: Option<Duration>,
    paused_for: Duration,
}

impl Playback {
    pub fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    pub fn toggle(&mut self, elapsed: Duration) {
        if let Some(at) = self.paused_at.take() {
            self.paused_for += elapsed.saturating_sub(at);
        } else {
            self.paused_at = Some(elapsed);
        }
    }

    fn position(&self, elapsed: Duration) -> Duration {
        self.paused_at
            .unwrap_or(elapsed)
            .saturating_sub(self.paused_for)
    }
}

const TILT: f32 = -0.16;
const RX: f32 = 97.;
const RY: f32 = 27.;

fn orbit_point(angle: f32) -> (f32, f32) {
    let (s, c) = angle.sin_cos();
    let (tilt_sin, tilt_cos) = TILT.sin_cos();
    (
        RX * c * tilt_cos - RY * s * tilt_sin,
        RX * c * tilt_sin + RY * s * tilt_cos,
    )
}

fn angle_at(elapsed: Duration) -> f32 {
    let seconds = (elapsed.as_secs() % 4) as f32 + elapsed.subsec_nanos() as f32 * 1e-9;
    TAU * (seconds / 4.) - 0.53
}

// Images on the modal layer keep their drawing order. Cache the vector masks once
// so that the logo can cover the far half of the orbit, including the passing star.
struct Art {
    back: Image,
    front: Image,
    star: Image,
    dot: Image,
    glow: Image,
}

fn mask(path: &str, style: Style, w: u32, h: u32, color: impl Fn(f32, f32) -> [u8; 4]) -> Image {
    let (w, h) = (3 * w, 3 * h);
    let (alpha, _) = Mask::new(path)
        .style(style)
        .transform(Some(Transform::scale(3., 3.)))
        .size(w, h)
        .render();
    let mut rgba = Vec::with_capacity(alpha.len() * 4);
    for (i, coverage) in alpha.into_iter().enumerate() {
        let mut pixel = color(
            (i as u32 % w) as f32 / w as f32,
            (i as u32 / w) as f32 / h as f32,
        );
        pixel[3] = (u16::from(pixel[3]) * u16::from(coverage) / 255) as u8;
        rgba.extend_from_slice(&pixel);
    }
    Image::register(ImageData::new(w, h, rgba).expect("orbit mask dimensions"))
}

fn art() -> &'static Art {
    static ART: OnceLock<Art> = OnceLock::new();
    ART.get_or_init(|| {
        let white = |_, _| [255; 4];
        let (x, y) = orbit_point(0.);
        let arc = |sweep| {
            let path = format!(
                "M{} {}A{RX} {RY} {} 0 {sweep} {} {}",
                100. + x,
                36. + y,
                TILT.to_degrees(),
                100. - x,
                36. - y,
            );
            mask(&path, Stroke::new(1.15).into(), 200, 72, white)
        };
        let fill = Style::Fill(Fill::NonZero);
        let circle = "M16 0A16 16 0 1 1 16 32A16 16 0 1 1 16 0Z";
        let star_path = "M16 1L20.3 10.3L30.3 11.4L23 18.3L24.8 28.3L16 23.1L7.2 28.3L9 18.3L1.7 11.4L11.7 10.3Z";
        Art {
            back: arc(0),
            front: arc(1),
            star: mask(star_path, fill, 32, 32, |x, y| {
                let light = 1. - (0.25 * x + 0.75 * y);
                [255, (172. + 72. * light) as u8, (77. + 120. * light) as u8, 255]
            }),
            dot: mask(circle, fill, 32, 32, white),
            glow: mask(circle, fill, 32, 32, |x, y| {
                let radius = (2. * x - 1.).hypot(2. * y - 1.);
                [255, 255, 255, (255. * (1. - radius).max(0.)) as u8]
            }),
        }
    })
}

pub(super) fn paint(ui: &mut Ui, stage: Rect, elapsed: Duration, playback: &Playback) {
    if !playback.paused() {
        ui.repaint_at(ui.now() + Duration::from_millis(33));
    }
    let angle = angle_at(playback.position(elapsed));
    let art = art();
    ui.p.rounded_gradient(stage, 10., rgb(0x261d38), rgb(0x45305d));
    for (x, y, r) in [
        (-182., -12., 0.7),
        (-167., 31., 1.),
        (-141., -39., 1.1),
        (-118., 13., 0.7),
        (-92., 44., 0.7),
        (-77., -44., 0.8),
        (-39., -19., 0.7),
        (0., 44., 0.9),
        (46., -45., 0.7),
        (63., 37., 0.9),
        (105., -26., 0.7),
        (127., 29., 0.7),
        (162., -33., 1.),
        (181., 12., 0.8),
    ] {
        ui.p.rounded(
            stage.center(2. * r, 2. * r).translate(x, y),
            r,
            rgb(0xa89bbf),
        );
    }
    let center = stage.translate(0., 2.);
    let square = |x, y, size| center.center(size, size).translate(x, y);
    let track = center.center(200., 72.);
    ui.clip(stage, |ui| {
        ui.p.image_tinted(
            art.glow,
            square(1., -1., 176.),
            rgb(0x996ccb).with_alpha(0.21),
        );
        ui.p.image_tinted(art.back, track, rgb(0x78667e));
        let comet = |ui: &mut Ui| {
            for i in (1..=6).rev() {
                let i = i as f32;
                let (x, y) = orbit_point(angle - i * 0.098);
                ui.p.image_tinted(
                    art.dot,
                    square(x, y, 4.4 - 0.38 * i),
                    rgb(0xffd78b).with_alpha(0.7 - 0.086 * i),
                );
            }
            let (x, y) = orbit_point(angle);
            let radius = 9.5 + 2.5 * (1. + angle.sin());
            ui.p.image_tinted(
                art.glow,
                square(x, y, 4.2 * radius),
                rgb(0xffc159).with_alpha(0.2),
            );
            ui.p.image(art.star, square(x, y, 2. * radius));
        };
        let in_front = angle.sin() >= 0.;
        if !in_front {
            comet(ui);
        }
        images::draw_logo(ui, square(0., -1., 76.));
        ui.p.image_tinted(art.front, track, rgb(0xb19ab0));
        if in_front {
            comet(ui);
        }
        for (x, y, s) in [(-121., -25., 7.), (127., 19., 6.)] {
            ui.p.icon(
                Icon::Sparkle.id(),
                square(x, y, s),
                rgb(0xfff2c9).with_alpha(0.58),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_lap_returns_to_the_same_position_and_depth() {
        for ms in [0, 17, 999, 2400, 3999] {
            let t = Duration::from_millis(ms);
            assert_eq!(angle_at(t), angle_at(t + Duration::from_secs(4)));
        }
        assert!(angle_at(Duration::from_secs(1)).sin() > 0.);
        assert!(angle_at(Duration::from_secs(3)).sin() < 0.);
        assert_eq!(orbit_point(std::f32::consts::PI).0.round(), -96.);
    }

    #[test]
    fn resuming_continues_from_the_paused_position() {
        let mut playback = Playback::default();
        let at = Duration::from_secs;
        playback.toggle(at(2));
        assert_eq!(playback.position(at(11)), at(2));
        playback.toggle(at(11));
        assert_eq!(playback.position(at(12)), at(3));
    }
}

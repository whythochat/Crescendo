//! Audio visualizers rendered in the Now Playing view, driven by the live
//! `Analysis` from the audio tap. All drawn natively and themed to the palette.

use crate::audio::Analysis;
use crate::theme;
use egui::{Color32, CornerRadius, Mesh, Painter, Pos2, Rect, Shape, Stroke, TextureHandle};

#[derive(Clone, Copy, PartialEq)]
pub enum VizKind {
    AlbumArt,
    Bars,
    Vinyl,
    Orbs,
    Particles,
    WolfVision,
}

impl VizKind {
    pub fn label(self) -> &'static str {
        match self {
            VizKind::AlbumArt => "Album art",
            VizKind::Bars => "Spectrum bars",
            VizKind::Vinyl => "Spinning vinyl",
            VizKind::Orbs => "Reactive orbs",
            VizKind::Particles => "Particles",
            VizKind::WolfVision => "Wolf vision",
        }
    }
    pub const ALL: [VizKind; 6] = [
        VizKind::AlbumArt,
        VizKind::Bars,
        VizKind::Vinyl,
        VizKind::Orbs,
        VizKind::Particles,
        VizKind::WolfVision,
    ];
}

struct Particle {
    pos: Pos2,
    vel: egui::Vec2,
    life: f32,
    size: f32,
    color: Color32,
}

pub struct Visualizer {
    spectrum: Vec<f32>, // smoothed
    angle: f32,
    orb_phase: f32,
    wolf_phase: f32,
    particles: Vec<Particle>,
    last_beat: u64,
    rng: u32,
}

impl Visualizer {
    pub fn new() -> Self {
        Self {
            spectrum: vec![0.0; crate::audio::BINS],
            angle: 0.0,
            orb_phase: 0.0,
            wolf_phase: 0.0,
            particles: Vec::new(),
            last_beat: 0,
            rng: 0x2545_f491,
        }
    }

    fn rand(&mut self) -> f32 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x as f32 / u32::MAX as f32
    }

    pub fn render(
        &mut self,
        painter: &Painter,
        rect: Rect,
        a: &Analysis,
        kind: VizKind,
        dt: f32,
        pos: f64,
        art: Option<&TextureHandle>,
    ) {
        let dt = dt.clamp(0.0, 0.05);
        match kind {
            VizKind::AlbumArt => {}
            VizKind::Bars => self.bars(painter, rect, a),
            VizKind::Vinyl => self.vinyl(painter, rect, a, pos, art),
            VizKind::Orbs => self.orbs(painter, rect, a, dt),
            VizKind::Particles => self.particles_viz(painter, rect, a, dt),
            VizKind::WolfVision => self.wolf(painter, rect, a, dt),
        }
    }

    /// A dog-tuned visualizer: fast-scrolling, high-contrast blue/yellow bars
    /// (the two hues dogs see) that pulse with the music and flip colour on the
    /// beat — motion and contrast over fine detail.
    fn wolf(&mut self, painter: &Painter, rect: Rect, a: &Analysis, dt: f32) {
        self.wolf_phase += dt;
        let blue = theme::component();
        let yellow = theme::accent();
        let cols = 14i32;
        let bw = rect.width() / cols as f32;
        let scroll = (self.wolf_phase * 110.0) % (2.0 * bw);
        let beat = a.beat_strength > 0.4;
        let cy = rect.center().y;
        for i in -1..=cols {
            let x = rect.left() + i as f32 * bw + scroll;
            let even = i.rem_euclid(2) == 0;
            let col = if even ^ beat { blue } else { yellow };
            let wobble = 0.5 + 0.5 * (self.wolf_phase * 3.0 + i as f32 * 0.8).sin();
            let h = rect.height() * (0.18 + (0.55 * a.level + 0.25 * a.bass) * wobble);
            let r = Rect::from_min_max(
                egui::pos2(x, cy - h * 0.5),
                egui::pos2(x + bw * 0.78, cy + h * 0.5),
            );
            painter.rect_filled(r, CornerRadius::same(4), col);
        }
    }

    fn bars(&mut self, painter: &Painter, rect: Rect, a: &Analysis) {
        let n = a.spectrum.len().max(1);
        if self.spectrum.len() != n {
            self.spectrum = vec![0.0; n];
        }
        for i in 0..n {
            let target = a.spectrum[i];
            if target > self.spectrum[i] {
                self.spectrum[i] = target;
            } else {
                self.spectrum[i] *= 0.85; // slow decay
            }
        }

        let accent = theme::accent();
        let comp = theme::component();
        let gap = 2.0;
        let bw = (rect.width() - gap * (n as f32 - 1.0)) / n as f32;
        let base_y = rect.bottom() - rect.height() * 0.06;
        let max_h = rect.height() * 0.9;
        for i in 0..n {
            let h = (self.spectrum[i] * max_h).max(2.0);
            let x = rect.left() + i as f32 * (bw + gap);
            let t = i as f32 / (n as f32 - 1.0);
            let col = lerp_color(accent, comp, t);
            let r = Rect::from_min_max(egui::pos2(x, base_y - h), egui::pos2(x + bw, base_y));
            painter.rect_filled(r, CornerRadius::same(2), col);
        }
    }

    fn vinyl(
        &mut self,
        painter: &Painter,
        rect: Rect,
        a: &Analysis,
        pos: f64,
        art: Option<&TextureHandle>,
    ) {
        let c = rect.center();
        let radius = rect.width().min(rect.height()) * 0.45;
        // Rotation tracks playback position (33⅓ RPM ≈ 1.8 s/rev), so scratching
        // the audio visibly turns the record back and forth.
        self.angle = (pos * std::f64::consts::TAU / 1.8) as f32;

        painter.circle_filled(c, radius, Color32::from_rgb(18, 18, 20));
        let groove = Color32::from_rgba_unmultiplied(255, 255, 255, 10);
        let mut rr = radius * 0.97;
        while rr > radius * 0.42 {
            painter.circle_stroke(c, rr, Stroke::new(1.0, groove));
            rr -= radius * 0.045;
        }

        let label_r = radius * 0.42;
        match art {
            Some(tex) => paint_rotated_image(painter, c, label_r, tex, self.angle),
            None => {
                painter.circle_filled(c, label_r, theme::component());
            }
        }
        painter.circle_filled(c, radius * 0.03, theme::cover());
        let ring = Stroke::new(2.0 + a.bass * 5.0, theme::accent().linear_multiply(0.6));
        painter.circle_stroke(c, radius, ring);
    }

    fn orbs(&mut self, painter: &Painter, rect: Rect, a: &Analysis, dt: f32) {
        self.orb_phase += dt;
        let c = rect.center();
        let base = rect.width().min(rect.height());
        let accent = theme::accent();
        let comp = theme::component();
        let n = a.spectrum.len().max(1);
        let count = 6;
        for i in 0..count {
            let ph = self.orb_phase * 0.5 + i as f32 * 1.05;
            let dist = base * 0.18 * (1.0 + 0.4 * (ph * 0.7).sin()) + a.level * base * 0.12;
            let pos = egui::pos2(c.x + ph.cos() * dist, c.y + (ph * 1.3).sin() * dist);
            let spec = a.spectrum[(i * 7) % n];
            let r = base * 0.10 * (0.55 + 0.9 * spec) + a.bass * base * 0.06;
            let col = lerp_color(accent, comp, i as f32 / count as f32);
            for k in 0..3 {
                let rr = r * (1.0 + k as f32 * 0.55);
                let alpha = (70 - k * 20) as f32 / 255.0;
                painter.circle_filled(pos, rr, col.linear_multiply(alpha));
            }
        }
    }

    fn particles_viz(&mut self, painter: &Painter, rect: Rect, a: &Analysis, dt: f32) {
        let c = rect.center();
        if a.beat_count != self.last_beat {
            let n = (6.0 + a.beat_strength * 26.0) as usize;
            for _ in 0..n {
                let ang = self.rand() * std::f32::consts::TAU;
                let spd = 60.0 + self.rand() * 260.0 * (0.5 + a.beat_strength);
                let col = if self.rand() < 0.5 {
                    theme::accent()
                } else {
                    theme::component()
                };
                let size = 2.0 + self.rand() * 4.0;
                self.particles.push(Particle {
                    pos: c,
                    vel: egui::vec2(ang.cos() * spd, ang.sin() * spd),
                    life: 1.0,
                    size,
                    color: col,
                });
            }
            self.last_beat = a.beat_count;
        }
        if self.particles.len() > 1200 {
            let excess = self.particles.len() - 1200;
            self.particles.drain(0..excess);
        }
        self.particles.retain_mut(|p| {
            p.life -= dt * 0.9;
            p.vel *= 0.96;
            p.pos += p.vel * dt;
            if p.life > 0.0 {
                painter.circle_filled(p.pos, p.size * p.life.max(0.2), p.color.linear_multiply(p.life));
                true
            } else {
                false
            }
        });
        let pr = rect.width().min(rect.height()) * 0.08 * (1.0 + a.level * 2.0);
        painter.circle_filled(c, pr, theme::accent().linear_multiply(0.12 + a.bass * 0.3));
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t) as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

/// Paint a texture cropped to a circle of `radius` centered at `center`, with
/// the art rotated by `angle` (a spinning circular vinyl label). Built as a
/// triangle fan whose UVs sample the texture's inscribed circle.
fn paint_rotated_image(painter: &Painter, center: Pos2, radius: f32, tex: &TextureHandle, angle: f32) {
    const N: usize = 64;
    let mut mesh = Mesh::with_texture(tex.id());
    mesh.vertices.push(egui::epaint::Vertex {
        pos: center,
        uv: egui::pos2(0.5, 0.5),
        color: Color32::WHITE,
    });
    for i in 0..=N {
        let th = i as f32 / N as f32 * std::f32::consts::TAU;
        let pos = egui::pos2(center.x + th.cos() * radius, center.y + th.sin() * radius);
        // Rotate the sampled point in texture space so the label appears to spin.
        let uth = th - angle;
        let uv = egui::pos2(0.5 + 0.5 * uth.cos(), 0.5 + 0.5 * uth.sin());
        mesh.vertices.push(egui::epaint::Vertex {
            pos,
            uv,
            color: Color32::WHITE,
        });
    }
    for i in 1..=N as u32 {
        mesh.indices.extend_from_slice(&[0, i, i + 1]);
    }
    painter.add(Shape::mesh(mesh));
}

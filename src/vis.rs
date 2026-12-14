//! Audio visualisations: spectrum analyser, oscilloscope and peak meter.

use std::sync::Arc;
use std::time::Instant;

use egui::{Color32, CornerRadius, FontId, Mesh, Painter, Pos2, Rect, Stroke, Visuals, pos2};
use serde::{Deserialize, Serialize};

use crate::app::ACCENT;
use crate::audio::{Player, VIS_LEN};

const HOT: Color32 = Color32::from_rgb(0xFF, 0xD8, 0x96);
const CLIP: Color32 = Color32::from_rgb(0xF0, 0x4A, 0x3A);

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
}

/// Snap to physical pixels so bar edges stay crisp (no shimmering half-pixels).
fn snap(x: f32, ppp: f32) -> f32 {
    (x * ppp).round() / ppp
}

/// Vertical gradient quad.
fn grad_rect(mesh: &mut Mesh, r: Rect, bottom: Color32, top: Color32) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(r.left_bottom(), bottom);
    mesh.colored_vertex(r.right_bottom(), bottom);
    mesh.colored_vertex(r.right_top(), top);
    mesh.colored_vertex(r.left_top(), top);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

/// Horizontal gradient quad.
fn hgrad_rect(mesh: &mut Mesh, r: Rect, left: Color32, right: Color32) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(r.left_bottom(), left);
    mesh.colored_vertex(r.right_bottom(), right);
    mesh.colored_vertex(r.right_top(), right);
    mesh.colored_vertex(r.left_top(), left);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

// ---------------------------------------------------------------------------------------------

// Detect attacks before the display bars apply their slow decay.
#[derive(Default)]
struct OnsetDetector {
    previous: Vec<f32>,
    average: f32,
    cooldown: f32,
}

impl OnsetDetector {
    fn update(&mut self, bands: &[f32], dt: f32) -> bool {
        self.previous.resize(bands.len(), 0.0);
        let mut flux = 0.0;
        for (i, (&level, previous)) in bands.iter().zip(&mut self.previous).enumerate() {
            let rise = (level - *previous).max(0.0);
            let weight = if i < bands.len() / 3 { 1.0 } else { 0.6 };
            flux += weight * rise * rise;
            *previous = level;
        }
        let flux = (flux / bands.len().max(1) as f32).sqrt();
        self.cooldown = (self.cooldown - dt).max(0.0);
        let hit = self.cooldown == 0.0 && flux > (self.average * 2.0).max(0.022);
        self.average += (flux - self.average) * (1.0 - (-dt / 0.30).exp());
        if hit { self.cooldown = 0.12; }
        hit
    }
}

pub struct Spectrum {
    fft: Arc<dyn rustfft::Fft<f32>>,
    window: Vec<f32>,
    buf: Vec<rustfft::num_complex::Complex<f32>>,
    samples: Vec<f32>,
    pub bars: Vec<f32>,
    pub beat: bool,
    onset: OnsetDetector,
    pub peaks: Vec<f32>,
    last: Instant,
}

impl Spectrum {
    pub fn new(bands: usize) -> Self {
        let mut planner = rustfft::FftPlanner::new();
        let fft = planner.plan_fft_forward(VIS_LEN);
        let window = (0..VIS_LEN)
            .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / (VIS_LEN - 1) as f32).cos())
            .collect();
        Spectrum {
            fft,
            window,
            buf: vec![Default::default(); VIS_LEN],
            samples: Vec::with_capacity(VIS_LEN),
            bars: vec![0.0; bands],
            beat: false,
            onset: OnsetDetector::default(),
            peaks: vec![0.0; bands],
            last: Instant::now(),
        }
    }

    pub fn update(&mut self, player: &Player, active: bool) {
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = Instant::now();
        let bands = self.bars.len();
        let mut target = vec![0.0f32; bands];
        if active {
            let rate = player.vis_samples(&mut self.samples) as f32;
            if self.samples.len() == VIS_LEN {
                for (i, c) in self.buf.iter_mut().enumerate() {
                    *c = rustfft::num_complex::Complex::new(self.samples[i] * self.window[i], 0.0);
                }
                self.fft.process(&mut self.buf);
                let bin_hz = rate / VIS_LEN as f32;
                let (lo, hi) = (40.0f32, 18000.0f32.min(rate / 2.0));
                for (b, t) in target.iter_mut().enumerate() {
                    let f0 = lo * (hi / lo).powf(b as f32 / bands as f32);
                    let f1 = lo * (hi / lo).powf((b + 1) as f32 / bands as f32);
                    let x0 = f0 / bin_hz;
                    let x1 = f1 / bin_hz;
                    let i0 = (x0 as usize).max(1);
                    let i1 = (x1.ceil() as usize).max(i0 + 1).min(VIS_LEN / 2);
                    let m = if x1 - x0 < 1.5 {
                        // Narrower than an FFT bin: interpolate at the band centre so
                        // neighbouring bass bands don't show identical steps.
                        let xc = ((x0 + x1) * 0.5).max(1.0);
                        let k = (xc as usize).min(VIS_LEN / 2 - 2);
                        let fr = xc - k as f32;
                        self.buf[k].norm() * (1.0 - fr) + self.buf[k + 1].norm() * fr
                    } else {
                        self.buf[i0..i1].iter().fold(0.0f32, |m, c| m.max(c.norm()))
                    };
                    // Gentle tilt so highs aren't always tiny (pink-noise-ish compensation).
                    let tilt = (3.0 * ((f0 + f1) * 0.5 / 1000.0).log2()).max(0.0);
                    let db = 20.0 * (m / (VIS_LEN as f32 / 4.0)).max(1e-9).log10() + tilt;
                    *t = ((db + 70.0) / 70.0).clamp(0.0, 1.0);
                }
            }
        }
        self.beat = self.onset.update(&target, dt);
        for b in 0..bands {
            self.bars[b] = if target[b] > self.bars[b] {
                self.bars[b] + (target[b] - self.bars[b]) * 0.65
            } else {
                (self.bars[b] - 1.5 * dt).max(target[b])
            };
            self.peaks[b] =
                if self.bars[b] > self.peaks[b] { self.bars[b] } else { (self.peaks[b] - 0.45 * dt).max(0.0) };
        }
    }

    pub fn idle(&self) -> bool {
        self.bars.iter().chain(self.peaks.iter()).all(|v| *v <= 0.001)
    }

    /// Bars standing on `base` (y), growing up to `rect.top()`; optional mirror below.
    pub fn paint(&self, p: &Painter, rect: Rect, visuals: &Visuals, reflect: bool) {
        let ppp = p.ctx().pixels_per_point();
        let bands = self.bars.len();
        let base = if reflect { rect.top() + rect.height() * 0.80 } else { rect.bottom() };
        let h = base - rect.top();
        let slot = rect.width() / bands as f32;
        let gap = (slot * 0.18).clamp(1.0 / ppp, 4.0);
        let bottom = if visuals.dark_mode { ACCENT.gamma_multiply(0.55) } else { ACCENT.gamma_multiply(0.85) };
        let mut mesh = Mesh::default();
        let mut refl = Mesh::default();
        let cap_col = if visuals.dark_mode { Color32::from_white_alpha(170) } else { Color32::from_black_alpha(130) };
        for b in 0..bands {
            let x0 = snap(rect.left() + b as f32 * slot + gap * 0.5, ppp);
            let x1 = snap(rect.left() + (b + 1) as f32 * slot - gap * 0.5, ppp).max(x0 + 1.0 / ppp);
            let v = self.bars[b];
            if v > 0.002 {
                let top = snap(base - v * h, ppp);
                let top_col = lerp_color(ACCENT, HOT, v);
                grad_rect(&mut mesh, Rect::from_min_max(pos2(x0, top), pos2(x1, base)), bottom, top_col);
                if reflect {
                    let rh = (v * h * 0.35).min(rect.bottom() - base);
                    let r = Rect::from_min_max(pos2(x0, base + 1.0), pos2(x1, base + 1.0 + rh));
                    // mirrored: bright at the baseline, fading out
                    let i = refl.vertices.len() as u32;
                    refl.colored_vertex(r.left_top(), top_col.gamma_multiply(0.28));
                    refl.colored_vertex(r.right_top(), top_col.gamma_multiply(0.28));
                    refl.colored_vertex(r.right_bottom(), Color32::TRANSPARENT);
                    refl.colored_vertex(r.left_bottom(), Color32::TRANSPARENT);
                    refl.add_triangle(i, i + 1, i + 2);
                    refl.add_triangle(i, i + 2, i + 3);
                }
            }
            let pk = self.peaks[b];
            if pk > 0.01 {
                let y = snap(base - pk * h, ppp) - 2.0 / ppp;
                let cap = Rect::from_min_max(pos2(x0, y - (if reflect { 2.0 } else { 1.0 })), pos2(x1, y));
                p.rect_filled(cap, CornerRadius::ZERO, cap_col);
            }
        }
        p.add(mesh);
        if reflect {
            p.add(refl);
        }
    }
}

// ---------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum VisMode {
    #[default]
    Spectrum,
    Oscilloscope,
    PeakMeter,
}

impl VisMode {
    pub const ALL: [VisMode; 3] = [VisMode::Spectrum, VisMode::Oscilloscope, VisMode::PeakMeter];
    pub fn label(self) -> &'static str {
        match self {
            VisMode::Spectrum => "Spectrum",
            VisMode::Oscilloscope => "Oscilloscope",
            VisMode::PeakMeter => "Peak meter",
        }
    }
}

pub struct Visualizer {
    pub spec: Spectrum,
    l: Vec<f32>,
    r: Vec<f32>,
    rate: u32,
    level: [f32; 2],
    hold: [f32; 2],
    hold_age: [f32; 2],
    last: Instant,
    active: bool,
}

fn to_unit(db: f32) -> f32 {
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

impl Visualizer {
    pub fn new() -> Self {
        Visualizer {
            spec: Spectrum::new(72),
            l: Vec::with_capacity(VIS_LEN),
            r: Vec::with_capacity(VIS_LEN),
            rate: 44100,
            level: [0.0; 2],
            hold: [0.0; 2],
            hold_age: [0.0; 2],
            last: Instant::now(),
            active: false,
        }
    }

    pub fn update(&mut self, player: &Player, active: bool, mode: VisMode) {
        let dt = self.last.elapsed().as_secs_f32().min(0.1);
        self.last = Instant::now();
        self.active = active;
        match mode {
            VisMode::Spectrum => self.spec.update(player, active),
            _ => {
                self.spec.update(player, false);
                if active {
                    self.rate = player.vis_stereo(&mut self.l, &mut self.r);
                } else {
                    self.l.iter_mut().chain(self.r.iter_mut()).for_each(|s| *s *= 0.8);
                }
            }
        }
        // Peak levels from the last ~1/25 s.
        let n = ((self.rate / 25) as usize).min(self.l.len());
        for (c, buf) in [&self.l, &self.r].into_iter().enumerate() {
            let pk = if active && n > 0 {
                buf[buf.len() - n..].iter().fold(0.0f32, |m, s| m.max(s.abs()))
            } else {
                0.0
            };
            let target = to_unit(20.0 * pk.max(1e-6).log10());
            self.level[c] = if target > self.level[c] {
                target
            } else {
                (self.level[c] - dt * 0.9).max(target)
            };
            self.hold_age[c] += dt;
            if self.level[c] >= self.hold[c] {
                self.hold[c] = self.level[c];
                self.hold_age[c] = 0.0;
            } else if self.hold_age[c] > 1.2 {
                self.hold[c] = (self.hold[c] - dt * 0.6).max(self.level[c]);
            }
        }
    }

    pub fn idle(&self) -> bool {
        !self.active
            && self.spec.idle()
            && self.level.iter().chain(self.hold.iter()).all(|v| *v <= 0.001)
            && self.l.iter().all(|s| s.abs() < 1e-4)
    }

    pub fn paint(&self, p: &Painter, rect: Rect, mode: VisMode, visuals: &Visuals, large: bool) {
        match mode {
            VisMode::Spectrum => self.spec.paint(p, rect, visuals, large),
            VisMode::Oscilloscope => self.paint_scope(p, rect, visuals, large),
            VisMode::PeakMeter => self.paint_meter(p, rect, visuals, large),
        }
    }

    fn paint_scope(&self, p: &Painter, rect: Rect, visuals: &Visuals, large: bool) {
        let grid = if visuals.dark_mode { Color32::from_white_alpha(18) } else { Color32::from_black_alpha(20) };
        p.line_segment([pos2(rect.left(), rect.center().y), pos2(rect.right(), rect.center().y)], Stroke::new(1.0, grid));
        if self.l.len() < 64 {
            return;
        }
        // ~40 ms window, triggered on a rising zero crossing so the wave stands still.
        let win = ((self.rate as usize) / 25).clamp(256, self.l.len() / 2);
        let search_end = self.l.len() - win;
        let start = (search_end / 2..search_end)
            .rev()
            .find(|&i| i > 0 && self.l[i - 1] < 0.0 && self.l[i] >= 0.0)
            .unwrap_or(search_end);
        let pts_n = (rect.width() as usize).clamp(64, 1200);
        let amp = rect.height() * 0.45;
        let width = if large { 2.2 } else { 1.4 };
        for (buf, col) in [(&self.r, HOT.gamma_multiply(0.7)), (&self.l, ACCENT)] {
            let pts: Vec<Pos2> = (0..pts_n)
                .map(|k| {
                    let i = start + k * win / pts_n;
                    let x = rect.left() + rect.width() * k as f32 / (pts_n - 1) as f32;
                    pos2(x, rect.center().y - buf[i].clamp(-1.0, 1.0) * amp)
                })
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(width, col)));
        }
    }

    fn paint_meter(&self, p: &Painter, rect: Rect, visuals: &Visuals, large: bool) {
        let ppp = p.ctx().pixels_per_point();
        let text = visuals.weak_text_color();
        let label_w = if large { 34.0 } else { 18.0 };
        let font = FontId::proportional(if large { 16.0 } else { 10.0 });
        let scale_h = if rect.height() > 50.0 { font.size + 6.0 } else { 0.0 };
        let area = Rect::from_min_max(pos2(rect.left() + label_w, rect.top()), pos2(rect.right() - 6.0, rect.bottom() - scale_h));
        let gap = (area.height() * 0.15).clamp(2.0, 16.0);
        let bar_h = ((area.height() - gap) / 2.0).max(2.0);
        let track = if visuals.dark_mode { Color32::from_white_alpha(14) } else { Color32::from_black_alpha(16) };
        for c in 0..2 {
            let y0 = snap(area.top() + c as f32 * (bar_h + gap), ppp);
            let row = Rect::from_min_max(pos2(area.left(), y0), pos2(area.right(), snap(y0 + bar_h, ppp)));
            p.rect_filled(row, CornerRadius::same(2), track);
            p.text(pos2(rect.left() + label_w * 0.4, row.center().y), egui::Align2::CENTER_CENTER, ["L", "R"][c], font.clone(), text);
            let v = self.level[c];
            if v > 0.001 {
                let x = snap(area.left() + area.width() * v, ppp);
                let mut mesh = Mesh::default();
                // segments: accent -> gold up to -6 dB, gold -> red above
                let x6 = area.left() + area.width() * to_unit(-6.0);
                let r1 = Rect::from_min_max(row.min, pos2(x.min(x6), row.bottom()));
                hgrad_rect(&mut mesh, r1, ACCENT.gamma_multiply(0.6), lerp_color(ACCENT, HOT, r1.width() / (x6 - area.left())));
                if x > x6 {
                    let r2 = Rect::from_min_max(pos2(x6, row.top()), pos2(x, row.bottom()));
                    hgrad_rect(&mut mesh, r2, HOT, lerp_color(HOT, CLIP, (x - x6) / (area.right() - x6)));
                }
                p.add(mesh);
            }
            let hx = snap(area.left() + area.width() * self.hold[c], ppp);
            if self.hold[c] > 0.01 {
                let col = if self.hold[c] > to_unit(-0.5) { CLIP } else { visuals.strong_text_color() };
                p.rect_filled(Rect::from_min_max(pos2(hx - 2.0, row.top()), pos2(hx, row.bottom())), CornerRadius::ZERO, col);
            }
        }
        if scale_h > 0.0 {
            for db in [-60, -50, -40, -30, -20, -10, -6, -3, 0] {
                let x = snap(area.left() + area.width() * to_unit(db as f32), ppp);
                let y = area.bottom() + 2.0;
                p.line_segment([pos2(x, y), pos2(x, y + 3.0)], Stroke::new(1.0, text));
                if large || db % 10 == 0 || db == -6 || db == -3 {
                    p.text(pos2(x, y + 4.0), egui::Align2::CENTER_TOP, db.to_string(), font.clone(), text);
                }
            }
        }
    }
}

#[cfg(test)]
mod beat_tests {
    use super::*;
    #[test]
    fn responds_to_attacks_and_holds_during_sustained_audio() {
        let mut d = OnsetDetector::default();
        for level in [0.0; 20] { assert!(!d.update(&[level; 40], 0.016)); }
        for _ in 0..3 {
            assert!(d.update(&[0.6; 40], 0.016));
            for _ in 0..20 { assert!(!d.update(&[0.6; 40], 0.016)); }
            assert!(!d.update(&[0.0; 40], 0.016));
        }
    }
}

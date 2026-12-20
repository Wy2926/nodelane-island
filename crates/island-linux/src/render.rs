//! Software rasterizer for the X11 shell.
//!
//! The Windows shell delegates blob shading to a Direct3D single-pass SDF
//! pipeline (`crates/island-win/src/render/blob.hlsl`). On Linux this file
//! rasterizes the same `island_core` scene on the CPU: every cluster is
//! evaluated into a scratch layer in premultiplied RGBA, then composited with
//! the smooth-min blob silhouette, its stroke and drop shadow into the shared
//! premultiplied BGRA surface that `x11` uploads. It is deliberately
//! dependency-free so the first Linux PR can land without pulling in wgpu.

use std::sync::Arc;
use std::time::Duration;

use fontdue::{Font, FontSettings};
use island_core::DrawCommand;
use island_core::geometry::Point;
use island_core::layout::{Paint, ScrollRun, TextMeasurer, Toggle};
use island_core::scene::{Cluster, SceneBlob};
use island_core::stage::Stage;
use island_core::view::{
    Button, Canvas, CanvasBrush, CanvasOp, Color, ProgressBar, Rect, Ring, Size, Symbol, Text,
    TextStyle,
};

/// Text measurer backed by a single fontdue face.
pub struct Measurer {
    face: Font,
}

impl Measurer {
    pub fn load() -> Result<Self, String> {
        let mut tries: Vec<(String, u32)> = Vec::new();
        for base in [
            "/usr/share/fonts/truetype",
            "/usr/share/fonts",
            "/usr/local/share/fonts",
        ] {
            for rel in [
                "dejavu/DejaVuSans.ttf",
                "liberation/LiberationSans-Regular.ttf",
                "liberation2/LiberationSans-Regular.ttf",
                "droid/DroidSansFallbackFull.ttf",
                "wqy/wqy-zenhei.ttc",
            ] {
                tries.push((format!("{base}/{rel}"), 0));
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            tries.push((
                format!(
                    "{home}/.local/share/fonts/JetBrainsMono/JetBrainsMonoNerdFont-Regular.ttf"
                ),
                0,
            ));
        }
        tries.push((
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc".to_string(),
            2,
        ));

        let mut last = String::from("no font files found");
        for (path, index) in tries {
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let settings = FontSettings {
                collection_index: index,
                ..FontSettings::default()
            };
            match Font::from_bytes(bytes, settings) {
                Ok(face) => return Ok(Self { face }),
                Err(err) => last = format!("{path}: {err}"),
            }
        }
        Err(last)
    }

    fn advance(&self, ch: char, size: f32, tracking: f32) -> f32 {
        let m = self.face.metrics(ch, size);
        m.advance_width + tracking * size
    }
}

impl TextMeasurer for Measurer {
    fn measure(&self, text: &str, style: TextStyle, max_width: f32, lines: u8) -> Size {
        let m = style.metrics();
        let mut rows = Vec::new();
        for paragraph in text.split('\n') {
            let mut current = String::new();
            let mut width = 0.0;
            for ch in paragraph.chars() {
                let adv = self.advance(ch, m.size, m.tracking);
                if !current.is_empty() && width + adv > max_width && max_width > 0.0 {
                    rows.push(width);
                    current.clear();
                    width = 0.0;
                }
                current.push(ch);
                width += adv;
            }
            rows.push(width);
        }
        let widest = rows
            .iter()
            .copied()
            .fold(0.0_f32, f32::max)
            .min(if max_width > 0.0 { max_width } else { f32::MAX });
        let shown = if lines == 0 {
            rows.len()
        } else {
            rows.len().min(lines as usize)
        };
        Size::new(widest, m.line_height * shown as f32)
    }
}

/// Premultiplied RGBA canvas covering the window in physical pixels.
pub struct Surface {
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    pub pixels: Vec<[f32; 4]>,
}

impl Surface {
    pub fn new(width: u16, height: u16, scale: f32) -> Self {
        Self {
            width: width as usize,
            height: height as usize,
            scale,
            pixels: vec![[0.0; 4]; width as usize * height as usize],
        }
    }

    fn clear(&mut self) {
        self.pixels.fill([0.0; 4]);
    }

    /// Convert the floating point surface into the premultiplied BGRA bytes
    /// that `x11::X11::present` uploads into the depth-32 window.
    pub fn to_bgra(&self, out: &mut Vec<u8>) {
        out.clear();
        out.reserve(self.pixels.len() * 4);
        for p in &self.pixels {
            let a = p[3].clamp(0.0, 1.0);
            out.push((p[2].clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push((p[1].clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push((p[0].clamp(0.0, 1.0) * 255.0).round() as u8);
            out.push((a * 255.0).round() as u8);
        }
    }
}

struct Layer {
    width: usize,
    height: usize,
    /// Origin of the layer in window pixels.
    origin: (i32, i32),
    pixels: Vec<[f32; 4]>,
}

impl Layer {
    fn new(origin: (i32, i32), width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            origin,
            pixels: vec![[0.0; 4]; width * height],
        }
    }

    fn blend(&mut self, x: i32, y: i32, color: [f32; 4]) {
        let lx = x - self.origin.0;
        let ly = y - self.origin.1;
        if lx < 0 || ly < 0 || lx >= self.width as i32 || ly >= self.height as i32 {
            return;
        }
        let a = color[3];
        if a <= 0.0 {
            return;
        }
        let dst = &mut self.pixels[ly as usize * self.width + lx as usize];
        dst[0] = color[0] + dst[0] * (1.0 - a);
        dst[1] = color[1] + dst[1] * (1.0 - a);
        dst[2] = color[2] + dst[2] * (1.0 - a);
        dst[3] = a + dst[3] * (1.0 - a);
    }
}

fn color_rgba(c: Color, alpha: f32) -> [f32; 4] {
    let a = (c.a as f32 / 255.0) * alpha;
    [
        c.r as f32 / 255.0 * a,
        c.g as f32 / 255.0 * a,
        c.b as f32 / 255.0 * a,
        a,
    ]
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color {
        r: f(a.r, b.r),
        g: f(a.g, b.g),
        b: f(a.b, b.b),
        a: f(a.a, b.a),
    }
}

impl Surface {
    fn over(&mut self, x: i32, y: i32, color: [f32; 4]) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let a = color[3];
        if a <= 0.0 {
            return;
        }
        let dst = &mut self.pixels[y as usize * self.width + x as usize];
        dst[0] = color[0] + dst[0] * (1.0 - a);
        dst[1] = color[1] + dst[1] * (1.0 - a);
        dst[2] = color[2] + dst[2] * (1.0 - a);
        dst[3] = a + dst[3] * (1.0 - a);
    }
}

/// Smooth minimum matching `island_core::geometry::smooth_min`.
fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k <= 0.0 {
        return a.min(b);
    }
    let h = (0.5 + 0.5 * (b - a) / k).clamp(0.0, 1.0);
    b * (1.0 - h) + a * h - k * h * (1.0 - h)
}

/// Distance to the union of the cluster's blobs, in DIP.
fn cluster_distance(cluster: &Cluster, blobs: &[SceneBlob], p: Point) -> f32 {
    let indices = cluster.blobs();
    let mut dist = [f32::MAX; 8];
    for (slot, &index) in indices.iter().enumerate() {
        dist[slot] = blobs[index].contour.sdf(p);
    }
    let mut roots: Vec<usize> = (0..indices.len()).collect();
    let find = |roots: &mut Vec<usize>, mut i: usize| {
        while roots[i] != i {
            roots[i] = roots[roots[i]];
            i = roots[i];
        }
        i
    };
    for c in cluster.couplings() {
        let a = find(&mut roots, c.a as usize);
        let b = find(&mut roots, c.b as usize);
        if a != b {
            let merged = if dist[a] < dist[b] {
                roots[b] = a;
                smooth_min(dist[a], dist[b], c.k)
            } else {
                roots[a] = b;
                smooth_min(dist[a], dist[b], c.k)
            };
            let target = find(&mut roots, a);
            dist[target] = merged;
        }
    }
    let mut out = f32::MAX;
    for i in 0..indices.len() {
        out = out.min(dist[find(&mut roots, i)]);
    }
    out
}

/// Fallback capsule fill used when a Blob has no `Slot::Background` content:
/// on Windows the stock plugins paint the body; the Linux shell still needs a
/// readable pill when a plugin draws only foreground items.
const ISLAND_BG: Color = Color {
    r: 13,
    g: 15,
    b: 21,
    a: 242,
};
const DEFAULT_FG: Color = Color {
    r: 236,
    g: 239,
    b: 246,
    a: 255,
};

pub struct Renderer {
    pub surface: Surface,
    pub measurer: Measurer,
    bytes: Vec<u8>,
}

impl Renderer {
    pub fn new(width: u16, height: u16, scale: f32) -> Result<Self, String> {
        Ok(Self {
            surface: Surface::new(width, height, scale),
            measurer: Measurer::load()?,
            bytes: Vec::new(),
        })
    }

    /// Rasterize one frame. Returns the uploaded BGRA bytes.
    pub fn render<M: TextMeasurer>(&mut self, stage: &Stage<M>) -> &[u8] {
        self.surface.clear();
        let frame = stage.frame();
        for cluster in &frame.clusters {
            let blobs = &frame.blobs;
            let mut bounds = cluster.bounds;
            if let Some(morph) = cluster.morph_bounds {
                bounds = bounds.union(morph);
            }
            let margin = 24.0;
            let clip = Rect {
                x: (bounds.x - margin).max(0.0),
                y: (bounds.y - margin).max(0.0),
                width: bounds.width + margin * 2.0,
                height: bounds.height + margin * 2.0,
            };
            let s = self.surface.scale;
            let px0 = (clip.x * s).floor() as i32;
            let py0 = (clip.y * s).floor() as i32;
            let px1 = ((clip.x + clip.width) * s).ceil() as i32;
            let py1 = ((clip.y + clip.height) * s).ceil() as i32;
            let w = (px1 - px0).max(0) as usize;
            let h = (py1 - py0).max(0) as usize;
            if w == 0 || h == 0 {
                continue;
            }
            if px1 <= 0
                || py1 <= 0
                || px0 >= self.surface.width as i32
                || py0 >= self.surface.height as i32
            {
                continue;
            }

            // 1. Content layer: every DrawCommand of the cluster.
            let mut layer = Layer::new((px0, py0), w, h);
            let full = Rect {
                x: clip.x,
                y: clip.y,
                width: clip.width,
                height: clip.height,
            };
            stage.draw_cluster(cluster, |cmd| {
                self.paint_command(&mut layer, &cmd, full);
            });

            // 2. Composite: shadow -> body fill -> masked content -> stroke.
            let mut shared = vec![0.0_f32; w * h];
            for y in 0..h {
                let py = py0 + y as i32;
                if py >= self.surface.height as i32 {
                    break;
                }
                for x in 0..w {
                    let px = px0 + x as i32;
                    if px >= self.surface.width as i32 {
                        break;
                    }
                    let p = Point {
                        x: (px as f32 + 0.5) / s,
                        y: (py as f32 + 0.5) / s,
                    };
                    shared[y * w + x] = cluster_distance(cluster, blobs, p);
                }
            }

            // Shadow pass: soft falloff of the silhorette shifted down by the
            // key light offset. The contact shadow is folded in with a tighter
            // sigma, matching the two-layer shadow structs in `scene.rs`.
            for &index in cluster.blobs() {
                let blob = &blobs[index];
                for shadow in [blob.shadows.contact, blob.shadows.key] {
                    if shadow.opacity <= 0.0 || shadow.sigma <= 0.0 {
                        continue;
                    }
                    let radius = shadow.sigma * 3.0 * s;
                    let reach = (radius / s).ceil() as i32;
                    let cx0 = (clip.x * s).floor() as i32 - reach;
                    let cy0 = (clip.y * s).floor() as i32 - reach;
                    let cx1 = ((clip.x + clip.width) * s).ceil() as i32 + reach;
                    let cy1 = ((clip.y + clip.height) * s).ceil() as i32 + reach;
                    let ox = 0.0_f32;
                    let oy = shadow.offset_y;
                    let sigma_px = shadow.sigma * s;
                    for py in cy0.max(py0)..cy1.min(py1) {
                        for px in cx0.max(px0)..cx1.min(px1) {
                            let p = Point {
                                x: (px as f32 + 0.5) / s - ox,
                                y: (py as f32 + 0.5) / s - oy,
                            };
                            let d = blob.contour.sdf(p);
                            let t = d * s / (sigma_px * 2.5);
                            let fall = if t <= -1.0 {
                                1.0
                            } else if t >= 1.0 {
                                0.0
                            } else {
                                let u = (1.0 - t) * 0.5;
                                u * u * (3.0 - 2.0 * u)
                            };
                            let a = fall * shadow.opacity * blob.opacity;
                            if a > 0.002 {
                                self.surface.over(px, py, [0.0, 0.0, 0.0, a]);
                            }
                        }
                    }
                }
            }

            // Body + content + stroke pass.
            let has_bg = !cluster.blobs().is_empty()
                && cluster
                    .blobs()
                    .iter()
                    .all(|&i| stage.has_background(&blobs[i].id));
            let mut content = layer.pixels;
            for y in 0..h {
                for x in 0..w {
                    let px = px0 + x as i32;
                    let py = py0 + y as i32;
                    let d = shared[y * w + x];
                    let cov = (0.5 - d * s).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let mut pixel = if has_bg {
                            [0.0; 4]
                        } else {
                            color_rgba(ISLAND_BG, 1.0)
                        };
                        let src = &content[y * w + x];
                        let a = src[3] * cov;
                        pixel[0] = src[0] * cov + pixel[0] * (1.0 - a);
                        pixel[1] = src[1] * cov + pixel[1] * (1.0 - a);
                        pixel[2] = src[2] * cov + pixel[2] * (1.0 - a);
                        pixel[3] = a + pixel[3] * (1.0 - a);
                        self.surface.over(px, py, pixel);
                    }
                    // Hairline stroke along the silhouette.
                    let blob = &blobs[cluster.blobs()[0]];
                    let (top, bottom) = blob.stroke_alpha;
                    let alpha =
                        top + (bottom - top) * ((py as f32 / s) / self.surface.height as f32);
                    let edge = (0.5 - (d.abs() - 0.5) * s).clamp(0.0, 1.0) * alpha * blob.opacity;
                    if edge > 0.002 && cov <= 0.0 {
                        self.surface.over(px, py, color_rgba(blob.stroke, edge));
                    }
                }
            }
            content.clear();
        }

        self.surface.to_bgra(&mut self.bytes);
        &self.bytes
    }

    fn paint_command(&self, layer: &mut Layer, cmd: &DrawCommand<'_>, _clip: Rect) {
        let s = self.surface.scale;
        let opacity = cmd.opacity.clamp(0.0, 1.0);
        let color = |c: Option<Color>, fallback: Color| c.unwrap_or(fallback);
        let r = cmd.rect;
        match cmd.paint {
            Paint::Text(run) => {
                let fg = color(run.text.color, cmd.accent);
                self.draw_text(layer, r, &run.text, fg, opacity);
            }
            Paint::ScrollText(run) => {
                let fg = color(run.color, cmd.accent);
                self.draw_scroll(layer, r, run, fg, opacity, cmd.scroll_y);
            }
            Paint::Ring(ring) => {
                self.draw_ring(
                    layer,
                    r,
                    ring,
                    color(ring.color, cmd.accent),
                    opacity,
                    cmd.phase,
                );
            }
            Paint::ProgressBar(bar) => {
                self.draw_progress_bar(
                    layer,
                    r,
                    bar,
                    color(bar.progress.color, cmd.accent),
                    opacity,
                );
            }
            Paint::Button(button) => {
                self.draw_button(
                    layer,
                    r,
                    cmd.radius,
                    button,
                    cmd.accent,
                    opacity,
                    cmd.button_state,
                    cmd.button_feedback,
                    cmd.button_scale,
                );
            }
            Paint::Toggle(toggle) => {
                self.draw_toggle(layer, r, toggle, color(toggle.color, cmd.accent), opacity);
            }
            Paint::Canvas(canvas) => {
                self.draw_canvas(layer, r, canvas, opacity);
            }
            Paint::Spinner(spinner_color) => {
                self.draw_spinner(
                    layer,
                    r,
                    color(*spinner_color, cmd.accent),
                    opacity,
                    cmd.phase,
                );
            }
            Paint::Symbol(symbol) => {
                self.draw_symbol(layer, r, symbol, color(symbol.color, cmd.accent), opacity);
            }
            _ => {
                let _ = s;
            }
        }
    }

    fn draw_text(&self, layer: &mut Layer, rect: Rect, text: &Text, fg: Color, opacity: f32) {
        let s = self.surface.scale;
        let metrics = text.style.metrics();
        let size = metrics.size;
        let px_size = size * s;
        let line_h = metrics.line_height;
        let color = color_rgba(fg, opacity);
        let face = &self.measurer.face;
        let line_metrics = face.horizontal_line_metrics(px_size);
        let ascent = line_metrics.map(|m| m.ascent).unwrap_or(px_size * 0.8);
        let mut lines: Vec<&str> = text.content.split('\n').collect();
        if text.lines > 0 {
            lines.truncate(text.lines as usize);
        }
        let centering = metrics.line_height;
        for (row, line) in lines.iter().enumerate() {
            let top_dip = rect.y + row as f32 * line_h;
            let baseline = top_dip * s + (centering * s - line_h * s) * 0.5 + ascent;
            let mut pen = rect.x * s;
            let max_x = (rect.x + rect.width) * s;
            for ch in line.chars() {
                if ch == '\r' {
                    continue;
                }
                let (m, bitmap) = face.rasterize(ch, px_size);
                if pen + m.advance_width * 0.0 > max_x {
                    break;
                }
                if m.width > 0 && m.height > 0 {
                    let gx = pen.round() as i32 + m.xmin;
                    let gy = (baseline - (m.ymin + m.height as i32) as f32).round() as i32;
                    for by in 0..m.height {
                        for bx in 0..m.width {
                            let cov = bitmap[by * m.width + bx] as f32 / 255.0;
                            if cov <= 0.0 {
                                continue;
                            }
                            layer.blend(
                                gx + bx as i32,
                                gy + by as i32,
                                [
                                    color[0] * cov,
                                    color[1] * cov,
                                    color[2] * cov,
                                    color[3] * cov,
                                ],
                            );
                        }
                    }
                }
                pen += m.advance_width + metrics.tracking * px_size;
            }
        }
    }

    fn draw_scroll(
        &self,
        layer: &mut Layer,
        rect: Rect,
        run: &ScrollRun,
        fg: Color,
        opacity: f32,
        scroll_y: f32,
    ) {
        let text = Text {
            content: run.content.clone(),
            spans: Arc::from([]),
            truncate: Default::default(),
            scroll: None,
            style: run.style.role,
            color: Some(fg),
            fill_color: None,
            reveal: Default::default(),
            lines: 0,
            transition: None,
        };
        let _ = scroll_y;
        self.draw_text(layer, rect, &text, fg, opacity);
        let _ = run.lines;
    }

    fn draw_ring(
        &self,
        layer: &mut Layer,
        rect: Rect,
        ring: &Ring,
        fg: Color,
        opacity: f32,
        phase: f32,
    ) {
        let s = self.surface.scale;
        let fg = ring.color.unwrap_or(fg);
        let width = ring.width.unwrap_or(2.0).max(1.0);
        let center = (
            (rect.x + rect.width * 0.5) * s,
            (rect.y + rect.height * 0.5) * s,
        );
        let radius = (rect.width.min(rect.height) * 0.5 - width * 0.5).max(0.5) * s;
        let cx = center.0 / s;
        let cy = center.1 / s;
        let r = radius / s;
        let mut value = ring.value;
        if ring.binding.is_some() && value <= 0.0 {
            value = phase;
        }
        value = value.clamp(0.0, 1.0);
        // `start_angle` is degrees clockwise from the top; the rasterizer measures
        // clockwise from +X with Y pointing down.
        let start = (ring.start_angle - 90.0).to_radians();
        let sweep = value * std::f32::consts::TAU;
        // Track.
        self.arc(
            layer,
            cx,
            cy,
            r,
            width,
            0.0,
            std::f32::consts::TAU,
            color_rgba(fg, opacity * 0.18),
        );
        if sweep > 0.0 {
            let (a0, a1) = if ring.clockwise {
                (start, start + sweep)
            } else {
                (start - sweep, start)
            };
            self.arc(
                layer,
                cx,
                cy,
                r,
                width,
                a0,
                a1 - a0,
                color_rgba(fg, opacity),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn arc(
        &self,
        layer: &mut Layer,
        cx: f32,
        cy: f32,
        radius: f32,
        width: f32,
        start: f32,
        sweep: f32,
        color: [f32; 4],
    ) {
        let s = self.surface.scale;
        let extend = width * 0.5 + 1.0;
        let x0 = ((cx - radius - extend) * s).floor() as i32;
        let y0 = ((cy - radius - extend) * s).floor() as i32;
        let x1 = ((cx + radius + extend) * s).ceil() as i32;
        let y1 = ((cy + radius + extend) * s).ceil() as i32;
        let full = sweep.abs() >= std::f32::consts::TAU - 1e-3;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = Point {
                    x: (x as f32 + 0.5) / s,
                    y: (y as f32 + 0.5) / s,
                };
                let dx = p.x - cx;
                let dy = p.y - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let d = (dist - radius).abs() - width * 0.5;
                let cov = (0.5 - d * s).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                if !full {
                    let mut angle = dy.atan2(dx);
                    if angle < 0.0 {
                        angle += std::f32::consts::TAU;
                    }
                    let mut rel = (angle - start) % std::f32::consts::TAU;
                    if rel < 0.0 {
                        rel += std::f32::consts::TAU;
                    }
                    if rel > sweep {
                        continue;
                    }
                }
                layer.blend(
                    x,
                    y,
                    [
                        color[0] * cov,
                        color[1] * cov,
                        color[2] * cov,
                        color[3] * cov,
                    ],
                );
            }
        }
    }

    fn draw_progress_bar(
        &self,
        layer: &mut Layer,
        rect: Rect,
        bar: &ProgressBar,
        fg: Color,
        opacity: f32,
    ) {
        let s = self.surface.scale;
        let radius = (rect.height * 0.5).min(4.0);
        let track = rect;
        let pixel_track = color_rgba(bar.track, opacity);
        let x0 = (track.x * s).floor() as i32;
        let y0 = (track.y * s).floor() as i32;
        let x1 = ((track.x + track.width) * s).ceil() as i32;
        let y1 = ((track.y + track.height) * s).ceil() as i32;
        let hw = track.width * 0.5;
        let hh = track.height * 0.5;
        let cx = track.x + hw;
        let cy = track.y + hh;
        let r = radius;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = Point {
                    x: (x as f32 + 0.5) / s,
                    y: (y as f32 + 0.5) / s,
                };
                let dx = (p.x - cx).abs() - (hw - r).max(0.0);
                let dy = (p.y - cy).abs() - (hh - r).max(0.0);
                let d =
                    (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - d * s).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let bar_color = color_rgba(fg, opacity);
                let fill = if bar.indeterminate {
                    let head = ((p.x - track.x) / track.width.max(0.001) - 0.5) * 2.0;
                    (1.0 - head.abs()).max(0.0).powf(0.5)
                } else {
                    let value = bar.progress.value.clamp(0.0, 1.0);
                    ((value * track.width - (p.x - track.x)) / 0.5).clamp(0.0, 1.0)
                };
                let mut px = [
                    pixel_track[0] * cov,
                    pixel_track[1] * cov,
                    pixel_track[2] * cov,
                    pixel_track[3] * cov,
                ];
                let a = bar_color[3] * cov * fill;
                px[0] = bar_color[0] * cov * fill + px[0] * (1.0 - a);
                px[1] = bar_color[1] * cov * fill + px[1] * (1.0 - a);
                px[2] = bar_color[2] * cov * fill + px[2] * (1.0 - a);
                px[3] = a + px[3] * (1.0 - a);
                layer.blend(x, y, px);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_button(
        &self,
        layer: &mut Layer,
        rect: Rect,
        radius: f32,
        button: &Button,
        accent: Color,
        opacity: f32,
        state: f32,
        feedback: f32,
        scale: f32,
    ) {
        let r = if radius > 0.0 { radius } else { 8.0 };
        let base = accent;
        let (alpha, tint) = if button.selected {
            (0.22, 1.0)
        } else {
            (0.10 + 0.10 * feedback.clamp(0.0, 1.0), 0.85)
        };
        let _ = state;
        let c = mix(
            base,
            Color {
                r: 255,
                g: 255,
                b: 255,
                a: base.a,
            },
            1.0 - tint,
        );
        let color = color_rgba(c, opacity * alpha);
        let _ = scale;
        self.fill_rrect_in_layer(layer, rect, r, color);
    }

    fn fill_rrect_in_layer(&self, layer: &mut Layer, rect: Rect, radius: f32, color: [f32; 4]) {
        let s = self.surface.scale;
        let x0 = (rect.x * s).floor() as i32;
        let y0 = (rect.y * s).floor() as i32;
        let x1 = ((rect.x + rect.width) * s).ceil() as i32;
        let y1 = ((rect.y + rect.height) * s).ceil() as i32;
        let hw = rect.width * 0.5;
        let hh = rect.height * 0.5;
        let cx = rect.x + hw;
        let cy = rect.y + hh;
        let r = radius.min(hw).min(hh);
        for y in y0..y1 {
            for x in x0..x1 {
                let px = (x as f32 + 0.5) / s - cx;
                let py = (y as f32 + 0.5) / s - cy;
                let dx = px.abs() - (hw - r).max(0.0);
                let dy = py.abs() - (hh - r).max(0.0);
                let d =
                    (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - d * s).clamp(0.0, 1.0);
                if cov > 0.0 {
                    layer.blend(
                        x,
                        y,
                        [
                            color[0] * cov,
                            color[1] * cov,
                            color[2] * cov,
                            color[3] * cov,
                        ],
                    );
                }
            }
        }
    }

    fn draw_toggle(&self, layer: &mut Layer, rect: Rect, toggle: &Toggle, fg: Color, opacity: f32) {
        let radius = rect.height * 0.5;
        let on = color_rgba(fg, opacity * 0.85);
        let off = color_rgba(
            Color {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            },
            opacity * 0.16,
        );
        self.fill_rrect_in_layer(layer, rect, radius, if toggle.value { on } else { off });
        let knob = rect.height - 4.5;
        let kx = if toggle.value {
            rect.x + rect.width - knob - 2.25
        } else {
            rect.x + 2.25
        };
        let knob_rect = Rect {
            x: kx,
            y: rect.y + 2.25,
            width: knob,
            height: knob,
        };
        self.fill_rrect_in_layer(
            layer,
            knob_rect,
            knob * 0.5,
            color_rgba(DEFAULT_FG, opacity),
        );
    }

    fn draw_spinner(&self, layer: &mut Layer, rect: Rect, fg: Color, opacity: f32, phase: f32) {
        let width = 2.0;
        let cx = rect.x + rect.width * 0.5;
        let cy = rect.y + rect.height * 0.5;
        let r = (rect.width.min(rect.height) * 0.5 - width * 0.5).max(0.5);
        let start = phase * std::f32::consts::TAU;
        self.arc(
            layer,
            cx,
            cy,
            r,
            width,
            start,
            std::f32::consts::PI * 0.75,
            color_rgba(fg, opacity),
        );
    }

    fn draw_symbol(&self, layer: &mut Layer, rect: Rect, symbol: &Symbol, fg: Color, opacity: f32) {
        // SymbolId glyphs are private-use codepoints from the Windows icon
        // font; without that font we draw a neutral dot in the accent colour so
        // spacing stays identical to the Windows shell.
        let c = color_rgba(fg, opacity * 0.85);
        let d = rect.width.min(rect.height) * 0.38;
        let dot = Rect {
            x: rect.x + (rect.width - d) * 0.5,
            y: rect.y + (rect.height - d) * 0.5,
            width: d,
            height: d,
        };
        self.fill_rrect_in_layer(layer, dot, d * 0.5, c);
        let _ = symbol.id;
    }

    fn draw_canvas(&self, layer: &mut Layer, rect: Rect, canvas: &Canvas, opacity: f32) {
        // `Canvas` maps a design-space box onto `rect`; draw ops are in the
        // canvas' own coordinate system. `sx`/`sy` bridge into DIP, then
        // `Layer::blend` handles DIP -> pixels via the surface scale.
        let sx = rect.width / canvas.width.max(0.001);
        let sy = rect.height / canvas.height.max(0.001);
        let map = move |p: (f32, f32)| -> Point {
            Point {
                x: rect.x + p.0 * sx,
                y: rect.y + p.1 * sy,
            }
        };
        self.emit_canvas_ops(layer, &canvas.ops, &map, sx, sy, opacity, None);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_canvas_ops(
        &self,
        layer: &mut Layer,
        ops: &[CanvasOp],
        map: &impl Fn((f32, f32)) -> Point,
        sx: f32,
        sy: f32,
        opacity: f32,
        clip: Option<Rect>,
    ) {
        let scale = sx.min(sy);
        for op in ops {
            match op {
                CanvasOp::Line {
                    from,
                    to,
                    width,
                    color,
                } => {
                    let Some(color) = canvas_color(color, opacity) else {
                        continue;
                    };
                    self.fill_line(
                        layer,
                        map(*from),
                        map(*to),
                        (width * scale).max(0.5),
                        color,
                        clip,
                    );
                }
                CanvasOp::Rect {
                    rect,
                    corner,
                    color,
                } => {
                    let Some(color) = canvas_color(color, opacity) else {
                        continue;
                    };
                    let tl = map((rect.x, rect.y));
                    let br = map((rect.x + rect.width, rect.y + rect.height));
                    let dip = Rect {
                        x: tl.x,
                        y: tl.y,
                        width: (br.x - tl.x).abs(),
                        height: (br.y - tl.y).abs(),
                    };
                    self.fill_canvas_rect(layer, dip, corner * scale, color, clip);
                }
                CanvasOp::Path {
                    points,
                    width,
                    closed,
                    fill,
                    color,
                } => {
                    let Some(color) = canvas_color(color, opacity) else {
                        continue;
                    };
                    if points.len() < 2 {
                        continue;
                    }
                    let w = if *fill { 0.0 } else { (width * scale).max(0.5) };
                    for pair in points.windows(2) {
                        self.fill_line(layer, map(pair[0]), map(pair[1]), w.max(1.0), color, clip);
                    }
                    if *closed {
                        self.fill_line(
                            layer,
                            map(points[points.len() - 1]),
                            map(points[0]),
                            w.max(1.0),
                            color,
                            clip,
                        );
                    }
                }
                CanvasOp::Arc {
                    center,
                    radius,
                    start,
                    sweep,
                    width,
                    color,
                } => {
                    let Some(color) = canvas_color(color, opacity) else {
                        continue;
                    };
                    let c = map(*center);
                    self.arc_clipped(
                        layer,
                        c.x,
                        c.y,
                        radius * scale,
                        (width * scale).max(0.5),
                        *start,
                        *sweep * std::f32::consts::TAU,
                        color,
                        clip,
                    );
                }
                CanvasOp::Bezier {
                    from,
                    control1,
                    control2,
                    to,
                    width,
                    color,
                } => {
                    let Some(color) = canvas_color(color, opacity) else {
                        continue;
                    };
                    let c1 = *control1;
                    let c2 = control2.unwrap_or(*to);
                    let mut prev = map(*from);
                    for step in 1..=16 {
                        let t = step as f32 / 16.0;
                        let u = 1.0 - t;
                        let x = u * u * u * from.0
                            + 3.0 * u * u * t * c1.0
                            + 3.0 * u * t * t * c2.0
                            + t * t * t * to.0;
                        let y = u * u * u * from.1
                            + 3.0 * u * u * t * c1.1
                            + 3.0 * u * t * t * c2.1
                            + t * t * t * to.1;
                        let next = map((x, y));
                        self.fill_line(layer, prev, next, (width * scale).max(0.5), color, clip);
                        prev = next;
                    }
                }
                CanvasOp::Clip { rect, ops } => {
                    let tl = map((rect.x, rect.y));
                    let br = map((rect.x + rect.width, rect.y + rect.height));
                    let dip = Rect {
                        x: tl.x,
                        y: tl.y,
                        width: (br.x - tl.x).abs(),
                        height: (br.y - tl.y).abs(),
                    };
                    self.emit_canvas_ops(layer, ops, map, sx, sy, opacity, Some(dip));
                }
            }
        }
        let _ = sy;
    }

    fn fill_canvas_rect(
        &self,
        layer: &mut Layer,
        rect: Rect,
        radius: f32,
        color: [f32; 4],
        clip: Option<Rect>,
    ) {
        let s = self.surface.scale;
        let clip = clip.unwrap_or(Rect {
            x: f32::MIN,
            y: f32::MIN,
            width: f32::MAX,
            height: f32::MAX,
        });
        let x0 = (rect.x.max(clip.x) * s).floor() as i32;
        let y0 = (rect.y.max(clip.y) * s).floor() as i32;
        let x1 = ((rect.x + rect.width).min(clip.x + clip.width) * s).ceil() as i32;
        let y1 = ((rect.y + rect.height).min(clip.y + clip.height) * s).ceil() as i32;
        let hw = rect.width * 0.5;
        let hh = rect.height * 0.5;
        let cx = rect.x + hw;
        let cy = rect.y + hh;
        let r = radius.min(hw).min(hh);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = Point {
                    x: (x as f32 + 0.5) / s,
                    y: (y as f32 + 0.5) / s,
                };
                let dx = (p.x - cx).abs() - (hw - r).max(0.0);
                let dy = (p.y - cy).abs() - (hh - r).max(0.0);
                let d =
                    (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - r;
                let cov = (0.5 - d * s).clamp(0.0, 1.0);
                if cov > 0.0 {
                    layer.blend(
                        x,
                        y,
                        [
                            color[0] * cov,
                            color[1] * cov,
                            color[2] * cov,
                            color[3] * cov,
                        ],
                    );
                }
            }
        }
    }

    fn fill_line(
        &self,
        layer: &mut Layer,
        a: Point,
        b: Point,
        width: f32,
        color: [f32; 4],
        clip: Option<Rect>,
    ) {
        let s = self.surface.scale;
        let clip = clip.unwrap_or(Rect {
            x: f32::MIN,
            y: f32::MIN,
            width: f32::MAX,
            height: f32::MAX,
        });
        let x0 = ((a.x.min(b.x) - width).max(clip.x) * s).floor() as i32;
        let y0 = ((a.y.min(b.y) - width).max(clip.y) * s).floor() as i32;
        let x1 = ((a.x.max(b.x) + width).min(clip.x + clip.width) * s).ceil() as i32;
        let y1 = ((a.y.max(b.y) + width).min(clip.y + clip.height) * s).ceil() as i32;
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len2 = (dx * dx + dy * dy).max(1e-4);
        for y in y0..y1 {
            for x in x0..x1 {
                let p = Point {
                    x: (x as f32 + 0.5) / s,
                    y: (y as f32 + 0.5) / s,
                };
                let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
                let qx = a.x + dx * t;
                let qy = a.y + dy * t;
                let dist = ((p.x - qx).powi(2) + (p.y - qy).powi(2)).sqrt();
                let cov = (0.5 - (dist - width * 0.5) * s).clamp(0.0, 1.0);
                if cov > 0.0 {
                    layer.blend(
                        x,
                        y,
                        [
                            color[0] * cov,
                            color[1] * cov,
                            color[2] * cov,
                            color[3] * cov,
                        ],
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn arc_clipped(
        &self,
        layer: &mut Layer,
        cx: f32,
        cy: f32,
        radius: f32,
        width: f32,
        start: f32,
        sweep: f32,
        color: [f32; 4],
        clip: Option<Rect>,
    ) {
        let clip = clip.unwrap_or(Rect {
            x: f32::MIN,
            y: f32::MIN,
            width: f32::MAX,
            height: f32::MAX,
        });
        let s = self.surface.scale;
        let extend = width * 0.5 + 1.0;
        let x0 = ((cx - radius - extend).max(clip.x) * s).floor() as i32;
        let y0 = ((cy - radius - extend).max(clip.y) * s).floor() as i32;
        let x1 = ((cx + radius + extend).min(clip.x + clip.width) * s).ceil() as i32;
        let y1 = ((cy + radius + extend).min(clip.y + clip.height) * s).ceil() as i32;
        let full = sweep.abs() >= std::f32::consts::TAU - 1e-3;
        for y in y0..y1 {
            for x in x0..x1 {
                let p = Point {
                    x: (x as f32 + 0.5) / s,
                    y: (y as f32 + 0.5) / s,
                };
                let dx = p.x - cx;
                let dy = p.y - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let d = (dist - radius).abs() - width * 0.5;
                let cov = (0.5 - d * s).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                if !full {
                    let mut angle = dy.atan2(dx);
                    if angle < 0.0 {
                        angle += std::f32::consts::TAU;
                    }
                    let mut rel = (angle - start) % std::f32::consts::TAU;
                    if rel < 0.0 {
                        rel += std::f32::consts::TAU;
                    }
                    if rel > sweep {
                        continue;
                    }
                }
                layer.blend(
                    x,
                    y,
                    [
                        color[0] * cov,
                        color[1] * cov,
                        color[2] * cov,
                        color[3] * cov,
                    ],
                );
            }
        }
    }
}

fn canvas_color(brush: &CanvasBrush, opacity: f32) -> Option<[f32; 4]> {
    match brush {
        CanvasBrush::Solid(c) => Some(color_rgba(*c, opacity)),
        CanvasBrush::Gradient(g) => g.stops.first().map(|s| color_rgba(s.1, opacity)),
    }
}

/// Ticks used by the shell's `--render-once` self-test: advances the stage
/// until it settles and returns the seconds elapsed.
pub fn settle<M: TextMeasurer>(stage: &mut Stage<M>, start: Duration, limit: Duration) -> Duration {
    let mut now = start;
    let step = Duration::from_millis(16);
    let mut last = now;
    while now < limit {
        let changed = stage.advance(step.as_secs_f32(), now);
        now += step;
        last = now;
        if !changed && stage.is_settled() {
            break;
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use island_core::geometry::Viewport;
    use island_core::view::{CanvasGradient, GradientKind};

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    fn color(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    struct FixedMeasurer;

    impl TextMeasurer for FixedMeasurer {
        fn measure(&self, _text: &str, _style: TextStyle, _max_width: f32, _lines: u8) -> Size {
            Size::new(10.0, 10.0)
        }
    }

    fn empty_stage() -> Stage<FixedMeasurer> {
        let monitor = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        Stage::new(
            Viewport {
                monitor,
                work: monitor,
            },
            false,
            FixedMeasurer,
        )
    }

    // R1: color_rgba premultiplies sRGB channels by effective alpha.
    #[test]
    fn color_rgba_premultiplies_channels() {
        let white = color_rgba(color(255, 255, 255, 255), 1.0);
        assert!(white.iter().all(|v| approx(*v, 1.0)));
        let half = color_rgba(color(255, 0, 128, 255), 0.5);
        assert!(approx(half[0], 0.5));
        assert!(approx(half[1], 0.0));
        assert!(approx(half[2], (128.0 / 255.0) * 0.5));
        assert!(approx(half[3], 0.5));
    }

    #[test]
    fn color_rgba_zero_alpha_stays_transparent() {
        assert_eq!(color_rgba(color(255, 128, 64, 0), 1.0), [0.0; 4]);
        assert_eq!(color_rgba(color(255, 128, 64, 255), 0.0), [0.0; 4]);
    }

    // R2: mix clamps t and rounds endpoints/midpoints.
    #[test]
    fn mix_clamps_and_rounds() {
        let a = color(0, 10, 200, 255);
        let b = color(255, 250, 0, 0);
        assert_eq!(mix(a, b, -1.0), a);
        assert_eq!(mix(a, b, 2.0), b);
        assert_eq!(mix(a, b, 0.0), a);
        assert_eq!(mix(a, b, 1.0), b);
        let mid = mix(color(0, 0, 0, 0), color(255, 255, 255, 255), 0.5);
        assert_eq!((mid.r, mid.g, mid.b, mid.a), (128, 128, 128, 128));
        let quarter = mix(color(0, 100, 0, 0), color(100, 200, 0, 0), 0.25);
        assert_eq!((quarter.r, quarter.g), (25, 125));
    }

    // R3: smooth_min matches the geometric contract used by cluster_distance.
    #[test]
    fn smooth_min_degenerates_to_min_without_blending() {
        assert_eq!(smooth_min(3.0, 5.0, 0.0), 3.0);
        assert_eq!(smooth_min(3.0, 5.0, -2.0), 3.0);
        assert_eq!(smooth_min(-1.0, -4.0, 0.0), -4.0);
    }

    #[test]
    fn smooth_min_is_symmetric_and_never_exceeds_min() {
        for (a, b, k) in [(3.0, 5.0, 2.0), (-1.0, 1.0, 1.5), (0.0, 0.0, 0.4)] {
            let ab = smooth_min(a, b, k);
            let ba = smooth_min(b, a, k);
            assert!(approx(ab, ba), "asymmetric for {a},{b},{k}: {ab} vs {ba}");
            assert!(ab <= a.min(b) + 1e-6, "{ab} exceeds min of {a},{b}");
        }
    }

    #[test]
    fn smooth_min_plateaus_and_equal_inputs() {
        // Inputs at least k apart do not influence each other.
        assert!(approx(smooth_min(1.0, 10.0, 2.0), 1.0));
        // a == b falls by k/4.
        assert!(approx(smooth_min(1.0, 1.0, 2.0), 0.5));
        // Continuity: approaching the plateau still stays below min.
        assert!(smooth_min(1.0, 2.9, 2.0) <= 1.0);
    }

    // R4: to_bgra channel order, clamping and output reuse.
    #[test]
    fn surface_to_bgra_orders_and_clamps_channels() {
        let mut surface = Surface::new(2, 1, 1.0);
        surface.pixels[0] = [0.1, 0.2, 0.3, 0.4];
        surface.pixels[1] = [-1.0, 2.0, 0.5, 1.5];
        let mut out = vec![9, 9, 9, 9, 9];
        surface.to_bgra(&mut out);
        assert_eq!(out.len(), 8);
        assert_eq!(out[0], 77); // B
        assert_eq!(out[1], 51); // G
        assert_eq!(out[2], 26); // R
        assert_eq!(out[3], 102); // A
        assert_eq!(out[4..8], [128, 255, 0, 255]);
    }

    #[test]
    fn surface_new_is_zeroed_with_requested_dimensions() {
        let surface = Surface::new(3, 2, 2.0);
        assert_eq!(surface.width, 3);
        assert_eq!(surface.height, 2);
        assert!(approx(surface.scale, 2.0));
        assert_eq!(surface.pixels.len(), 6);
        assert!(surface.pixels.iter().all(|p| *p == [0.0; 4]));
    }

    // R5: premultiplied over compositing in Surface and Layer.
    #[test]
    fn surface_over_blends_premultiplied_source() {
        let mut surface = Surface::new(1, 1, 1.0);
        surface.pixels[0] = [0.4, 0.4, 0.4, 0.8];
        surface.over(0, 0, [0.5, 0.25, 0.0, 0.5]);
        let p = surface.pixels[0];
        assert!(approx(p[0], 0.7));
        assert!(approx(p[1], 0.45));
        assert!(approx(p[2], 0.2));
        assert!(approx(p[3], 0.9));
    }

    #[test]
    fn surface_over_ignores_out_of_bounds_and_transparent_sources() {
        let mut surface = Surface::new(2, 2, 1.0);
        surface.pixels[0] = [0.2, 0.2, 0.2, 0.5];
        surface.over(-1, 0, [1.0; 4]);
        surface.over(0, -1, [1.0; 4]);
        surface.over(2, 0, [1.0; 4]);
        surface.over(0, 2, [1.0; 4]);
        surface.over(0, 0, [1.0, 1.0, 1.0, 0.0]);
        assert_eq!(surface.pixels[0], [0.2, 0.2, 0.2, 0.5]);
        assert_eq!(surface.pixels[3], [0.0; 4]);
    }

    #[test]
    fn layer_blend_respects_origin_bounds_and_alpha() {
        let mut layer = Layer::new((10, 10), 2, 2);
        layer.blend(10, 10, [0.2, 0.4, 0.6, 0.5]);
        let p = layer.pixels[0];
        assert!(approx(p[0], 0.2));
        assert!(approx(p[1], 0.4));
        assert!(approx(p[2], 0.6));
        assert!(approx(p[3], 0.5));
        // Second source over the first: dst = src + dst * (1 - a).
        layer.blend(10, 10, [0.1, 0.0, 0.0, 0.5]);
        let p = layer.pixels[0];
        assert!(approx(p[0], 0.2));
        assert!(approx(p[1], 0.2));
        assert!(approx(p[2], 0.3));
        assert!(approx(p[3], 0.75));
        // Out of bounds in every direction and transparent source are no-ops.
        layer.blend(9, 10, [1.0; 4]);
        layer.blend(10, 9, [1.0; 4]);
        layer.blend(12, 10, [1.0; 4]);
        layer.blend(10, 12, [1.0; 4]);
        layer.blend(11, 11, [1.0; 4]);
        assert_eq!(layer.pixels[0], p);
        assert_eq!(layer.pixels[1], [0.0; 4]);
        assert_eq!(layer.pixels[2], [0.0; 4]);
        assert_eq!(layer.pixels[3], [1.0; 4]);
    }

    // R6: canvas brushes.
    #[test]
    fn canvas_color_handles_solid_and_gradient() {
        let solid = CanvasBrush::Solid(color(255, 128, 0, 255));
        let c = canvas_color(&solid, 0.5).expect("solid brush has a color");
        assert!(approx(c[0], 0.5));
        assert!(approx(c[1], (128.0 / 255.0) * 0.5));
        assert!(approx(c[2], 0.0));
        assert!(approx(c[3], 0.5));

        let gradient = CanvasBrush::Gradient(
            CanvasGradient {
                kind: GradientKind::Linear {
                    from: (0.0, 0.0),
                    to: (1.0, 0.0),
                },
                stops: Box::new([(0.0, color(255, 0, 0, 255)), (1.0, color(0, 0, 255, 255))]),
            }
            .into(),
        );
        let c = canvas_color(&gradient, 1.0).expect("gradient has a first stop");
        assert!(approx(c[0], 1.0));
        assert!(approx(c[2], 0.0));

        let empty = CanvasBrush::Gradient(
            CanvasGradient {
                kind: GradientKind::Linear {
                    from: (0.0, 0.0),
                    to: (1.0, 0.0),
                },
                stops: Box::new([]),
            }
            .into(),
        );
        assert!(canvas_color(&empty, 1.0).is_none());
    }

    // R7: text measurement (skipped when no system font is installed).
    #[test]
    fn measurer_reports_line_boxes_for_empty_and_multiline_text() {
        let Ok(measurer) = Measurer::load() else {
            return;
        };
        let label = TextStyle::Label.metrics();
        let empty = measurer.measure("", TextStyle::Label, 200.0, 0);
        assert_eq!(empty.width, 0.0);
        assert!(approx(empty.height, label.line_height));

        let three = measurer.measure("a\nb\nc", TextStyle::Label, 0.0, 0);
        assert!(approx(three.height, label.line_height * 3.0));
        let capped = measurer.measure("a\nb\nc", TextStyle::Label, 0.0, 2);
        assert!(approx(capped.height, label.line_height * 2.0));
        let one = measurer.measure("a\nb\nc", TextStyle::Label, 0.0, 1);
        assert!(approx(one.height, label.line_height));
    }

    #[test]
    fn measurer_wraps_only_when_max_width_is_positive() {
        let Ok(measurer) = Measurer::load() else {
            return;
        };
        let label = TextStyle::Label.metrics();
        let text = "abcdefghijklmnopqrstuvwxyz0123456789";
        let unwrapped = measurer.measure(text, TextStyle::Label, 0.0, 0);
        assert!(approx(unwrapped.height, label.line_height));
        assert!(unwrapped.width > 0.0);

        let wrapped = measurer.measure(text, TextStyle::Label, 40.0, 0);
        assert!(wrapped.height > label.line_height);
        assert!(wrapped.width <= 40.0 + 1e-4);
        // The cap applies to wrapped rows as well.
        let capped = measurer.measure(text, TextStyle::Label, 40.0, 1);
        assert!(approx(capped.height, label.line_height));
    }

    // R8: the renderer clears and serializes an empty scene.
    #[test]
    fn renderer_render_empty_stage_is_transparent_bgra() {
        let Ok(mut renderer) = Renderer::new(64, 48, 1.0) else {
            return;
        };
        let stage = empty_stage();
        let bytes = renderer.render(&stage);
        assert_eq!(bytes.len(), 64 * 48 * 4);
        assert!(bytes.iter().all(|b| *b == 0));
        assert!(renderer.surface.pixels.iter().all(|p| *p == [0.0; 4]));
    }

    // R9: settle terminates within the frame budget.
    #[test]
    fn settle_does_not_tick_when_limit_precedes_start() {
        let mut stage = empty_stage();
        let start = Duration::from_millis(50);
        let end = settle(&mut stage, start, Duration::from_millis(10));
        assert_eq!(end, start);
    }

    #[test]
    fn settle_advances_to_rest_and_bounds_overshoot() {
        let mut stage = empty_stage();
        let limit = Duration::from_millis(100);
        let end = settle(&mut stage, Duration::ZERO, limit);
        assert!(stage.is_settled());
        assert!(end > Duration::ZERO);
        assert!(end <= limit + Duration::from_millis(16));
    }
}

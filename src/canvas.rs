use crate::{capture::CapturedBgra, display::ScreenRect, qr::QrMatrix};
use anyhow::{Context, Result};
use std::{mem::size_of, ptr};
use windows::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
        DeleteObject, HGDIOBJ,
    },
    UI::WindowsAndMessaging::{CreateIconIndirect, HICON, ICONINFO},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
}

#[inline]
pub fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

#[inline]
pub fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

#[inline]
pub fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    Rgba::new(
        lerp_f32(f32::from(a.r), f32::from(b.r), t).round() as u8,
        lerp_f32(f32::from(a.g), f32::from(b.g), t).round() as u8,
        lerp_f32(f32::from(a.b), f32::from(b.b), t).round() as u8,
        lerp_f32(f32::from(a.a), f32::from(b.a), t).round() as u8,
    )
}

/// Critically-damped exponential transition step (`tau_secs` controls feel;
/// settles cleanly and reverses smoothly mid-flight). Returns `true` if still
/// moving toward `target`.
#[inline]
pub fn step_smooth(value: &mut f32, target: f32, dt_secs: f32, tau_secs: f32) -> bool {
    let diff = target - *value;
    if diff.abs() <= 0.004 {
        *value = target;
        return false;
    }
    let k = 1.0 - (-dt_secs.max(0.001) / tau_secs.max(0.005)).exp();
    *value += diff * k;
    if (target - *value).abs() <= 0.004 {
        *value = target;
        return false;
    }
    true
}

/// Premultiplied BGRA software surface suitable for both `UpdateLayeredWindow`
/// (`AC_SRC_ALPHA`) and standard GDI DIB blits.
pub struct Surface {
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

impl Surface {
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            bgra: vec![0u8; width * height * 4],
        }
    }

    pub fn clear(&mut self, c: Rgba) {
        let (pb, pg, pr, pa) = premul(c);
        for px in self.bgra.as_chunks_mut::<4>().0 {
            px[0] = pb;
            px[1] = pg;
            px[2] = pr;
            px[3] = pa;
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, c: Rgba, coverage: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let cov = coverage.clamp(0.0, 1.0);
        let sa = (c.a as f32 / 255.0) * cov;
        if sa <= 0.0005 {
            return;
        }

        let idx = (y as usize * self.width + x as usize) * 4;
        let inv = 1.0 - sa;

        let sr = (c.r as f32) * sa;
        let sg = (c.g as f32) * sa;
        let sb = (c.b as f32) * sa;
        let sa_u8 = sa * 255.0;

        let db = self.bgra[idx] as f32;
        let dg = self.bgra[idx + 1] as f32;
        let dr = self.bgra[idx + 2] as f32;
        let da = self.bgra[idx + 3] as f32;

        self.bgra[idx] = (sb + db * inv).round().clamp(0.0, 255.0) as u8;
        self.bgra[idx + 1] = (sg + dg * inv).round().clamp(0.0, 255.0) as u8;
        self.bgra[idx + 2] = (sr + dr * inv).round().clamp(0.0, 255.0) as u8;
        self.bgra[idx + 3] = (sa_u8 + da * inv).round().clamp(0.0, 255.0) as u8;
    }

    pub fn fill_rect_opaque(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Rgba) {
        let l = x0.max(0);
        let t = y0.max(0);
        let r = x1.min(self.width as i32);
        let b = y1.min(self.height as i32);
        if l >= r || t >= b {
            return;
        }

        let (pb, pg, pr, pa) = premul(c);
        for y in t..b {
            let row = (y as usize) * self.width * 4;
            for x in l..r {
                let idx = row + (x as usize) * 4;
                self.bgra[idx] = pb;
                self.bgra[idx + 1] = pg;
                self.bgra[idx + 2] = pr;
                self.bgra[idx + 3] = pa;
            }
        }
    }

    /// Punches a visually clear rounded cutout out of a backdrop while keeping
    /// alpha = 1 inside so Win32 `UpdateLayeredWindow` hit-testing never leaks
    /// clicks through the cutout to windows behind the overlay.
    pub fn punch_out_rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32) {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5).max(0.0);
        let hy = ((y1 - y0) * 0.5).max(0.0);
        let r = radius.min(hx).min(hy);

        let min_x = (x0.floor() as i32 - 2).max(0);
        let max_x = (x1.ceil() as i32 + 2).min(self.width as i32);
        let min_y = (y0.floor() as i32 - 2).max(0);
        let max_y = (y1.ceil() as i32 + 2).min(self.height as i32);

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let d = sd_rounded_box(px - cx, py - cy, hx, hy, r);
                if d < 0.75 {
                    let keep = ((d + 0.75) / 1.5).clamp(0.0, 1.0);
                    let idx = (y as usize * self.width + x as usize) * 4;
                    if keep <= 0.001 {
                        self.bgra[idx] = 0;
                        self.bgra[idx + 1] = 0;
                        self.bgra[idx + 2] = 0;
                        self.bgra[idx + 3] = 1;
                    } else {
                        self.bgra[idx] = (self.bgra[idx] as f32 * keep).round() as u8;
                        self.bgra[idx + 1] = (self.bgra[idx + 1] as f32 * keep).round() as u8;
                        self.bgra[idx + 2] = (self.bgra[idx + 2] as f32 * keep).round() as u8;
                        self.bgra[idx + 3] =
                            ((self.bgra[idx + 3] as f32 * keep).round() as u8).max(1);
                    }
                }
            }
        }
    }

    pub fn fill_rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, c: Rgba) {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5).max(0.0);
        let hy = ((y1 - y0) * 0.5).max(0.0);
        let r = radius.min(hx).min(hy);

        let min_x = (x0.floor() as i32 - 2).max(0);
        let max_x = (x1.ceil() as i32 + 2).min(self.width as i32);
        let min_y = (y0.floor() as i32 - 2).max(0);
        let max_y = (y1.ceil() as i32 + 2).min(self.height as i32);

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let d = sd_rounded_box(px - cx, py - cy, hx, hy, r);
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        thickness: f32,
        c: Rgba,
    ) {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5).max(0.0);
        let hy = ((y1 - y0) * 0.5).max(0.0);
        let r = radius.min(hx).min(hy);
        let half_t = thickness * 0.5;

        let pad = thickness.ceil() as i32 + 2;
        let min_x = (x0.floor() as i32 - pad).max(0);
        let max_x = (x1.ceil() as i32 + pad).min(self.width as i32);
        let min_y = (y0.floor() as i32 - pad).max(0);
        let max_y = (y1.ceil() as i32 + pad).min(self.height as i32);

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let d = sd_rounded_box(px - cx, py - cy, hx, hy, r).abs() - half_t;
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_soft_rounded_rect_glow(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        spread: f32,
        c: Rgba,
    ) {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5).max(0.0);
        let hy = ((y1 - y0) * 0.5).max(0.0);
        let r = radius.min(hx).min(hy);

        let pad = spread.ceil() as i32 + 2;
        let min_x = (x0.floor() as i32 - pad).max(0);
        let max_x = (x1.ceil() as i32 + pad).min(self.width as i32);
        let min_y = (y0.floor() as i32 - pad).max(0);
        let max_y = (y1.ceil() as i32 + pad).min(self.height as i32);

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let d = sd_rounded_box(px - cx, py - cy, hx, hy, r);
                if d > 0.0 && d < spread {
                    let t = 1.0 - (d / spread);
                    let falloff = t * t;
                    self.blend_pixel(x, y, c, falloff);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, c: Rgba) {
        let min_x = ((cx - radius).floor() as i32 - 2).max(0);
        let max_x = ((cx + radius).ceil() as i32 + 2).min(self.width as i32);
        let min_y = ((cy - radius).floor() as i32 - 2).max(0);
        let max_y = ((cy + radius).ceil() as i32 + 2).min(self.height as i32);

        for y in min_y..max_y {
            let dy = (y as f32 + 0.5) - cy;
            for x in min_x..max_x {
                let dx = (x as f32 + 0.5) - cx;
                let d = (dx * dx + dy * dy).sqrt() - radius;
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, radius: f32, thickness: f32, c: Rgba) {
        let half_t = thickness * 0.5;
        let extent = radius + half_t + 2.0;
        let min_x = ((cx - extent).floor() as i32).max(0);
        let max_x = ((cx + extent).ceil() as i32).min(self.width as i32);
        let min_y = ((cy - extent).floor() as i32).max(0);
        let max_y = ((cy + extent).ceil() as i32).min(self.height as i32);

        for y in min_y..max_y {
            let dy = (y as f32 + 0.5) - cy;
            for x in min_x..max_x {
                let dx = (x as f32 + 0.5) - cx;
                let d = ((dx * dx + dy * dy).sqrt() - radius).abs() - half_t;
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }

    pub fn draw_soft_circle_shadow(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        spread: f32,
        max_alpha: u8,
    ) {
        let outer = radius + spread;
        let min_x = ((cx - outer).floor() as i32 - 1).max(0);
        let max_x = ((cx + outer).ceil() as i32 + 1).min(self.width as i32);
        let min_y = ((cy - outer).floor() as i32 - 1).max(0);
        let max_y = ((cy + outer).ceil() as i32 + 1).min(self.height as i32);

        for y in min_y..max_y {
            let dy = (y as f32 + 0.5) - cy;
            for x in min_x..max_x {
                let dx = (x as f32 + 0.5) - cx;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < outer {
                    let t = ((outer - dist) / spread).clamp(0.0, 1.0);
                    let falloff = t * t;
                    self.blend_pixel(x, y, Rgba::new(0, 0, 0, max_alpha), falloff);
                }
            }
        }
    }

    pub fn draw_segment(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32, c: Rgba) {
        let half_t = thickness * 0.5;
        let pad = half_t + 2.0;
        let min_x = (x0.min(x1) - pad).floor() as i32;
        let max_x = (x0.max(x1) + pad).ceil() as i32;
        let min_y = (y0.min(y1) - pad).floor() as i32;
        let max_y = (y0.max(y1) + pad).ceil() as i32;

        let min_x = min_x.max(0);
        let max_x = max_x.min(self.width as i32);
        let min_y = min_y.max(0);
        let max_y = max_y.min(self.height as i32);

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let t = if len_sq > 1e-6 {
                    (((px - x0) * vx + (py - y0) * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let proj_x = x0 + vx * t;
                let proj_y = y0 + vy * t;
                let d = ((px - proj_x).hypot(py - proj_y)) - half_t;
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_triangle(
        &mut self,
        ax: f32,
        ay: f32,
        bx: f32,
        by: f32,
        cx: f32,
        cy: f32,
        corner_r: f32,
        c: Rgba,
    ) {
        let min_x = (ax.min(bx).min(cx).floor() as i32 - 2).max(0);
        let max_x = (ax.max(bx).max(cx).ceil() as i32 + 2).min(self.width as i32);
        let min_y = (ay.min(by).min(cy).floor() as i32 - 2).max(0);
        let max_y = (ay.max(by).max(cy).ceil() as i32 + 2).min(self.height as i32);

        // Exact Euclidean rounded-triangle SDF via incenter-scaled inner triangle.
        let side_a = (cx - bx).hypot(cy - by);
        let side_b = (ax - cx).hypot(ay - cy);
        let side_c = (bx - ax).hypot(by - ay);
        let perim = (side_a + side_b + side_c).max(1e-4);
        let area2 = ((bx - ax) * (cy - ay) - (by - ay) * (cx - ax)).abs();
        let inradius = area2 / perim;
        let r = corner_r.clamp(0.0, inradius * 0.72);

        let (pts, offset) = if r > 0.05 && inradius > 1e-3 {
            let ix = (side_a * ax + side_b * bx + side_c * cx) / perim;
            let iy = (side_a * ay + side_b * by + side_c * cy) / perim;
            let k = 1.0 - r / inradius;
            (
                [
                    (ix + k * (ax - ix), iy + k * (ay - iy)),
                    (ix + k * (bx - ix), iy + k * (by - iy)),
                    (ix + k * (cx - ix), iy + k * (cy - iy)),
                ],
                r,
            )
        } else {
            ([(ax, ay), (bx, by), (cx, cy)], 0.0)
        };

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let d = sd_polygon(&pts, px, py) - offset;
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }

    /// Strokes a rounded rectangle outline with an open centered gap along its
    /// bottom edge (used for the AirPlay-style screen projection glyph).
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_open_bottom_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        gap_half_width: f32,
        thickness: f32,
        c: Rgba,
    ) {
        let cx = (x0 + x1) * 0.5;
        let r = radius.min((x1 - x0) * 0.45).min((y1 - y0) * 0.45);
        let gap_left = (cx - gap_half_width).max(x0 + r);
        let gap_right = (cx + gap_half_width).min(x1 - r);

        let mut pts = Vec::with_capacity(44);
        pts.push((gap_left, y1));
        push_arc(
            &mut pts,
            x0 + r,
            y1 - r,
            r,
            std::f32::consts::FRAC_PI_2,
            std::f32::consts::PI,
            8,
        );
        push_arc(
            &mut pts,
            x0 + r,
            y0 + r,
            r,
            std::f32::consts::PI,
            std::f32::consts::PI * 1.5,
            8,
        );
        push_arc(
            &mut pts,
            x1 - r,
            y0 + r,
            r,
            std::f32::consts::PI * 1.5,
            std::f32::consts::TAU,
            8,
        );
        push_arc(
            &mut pts,
            x1 - r,
            y1 - r,
            r,
            0.0,
            std::f32::consts::FRAC_PI_2,
            8,
        );
        pts.push((gap_right, y1));

        self.stroke_open_polyline(&pts, thickness, c);
    }

    fn stroke_open_polyline(&mut self, pts: &[(f32, f32)], thickness: f32, c: Rgba) {
        if pts.len() < 2 {
            return;
        }
        let half_t = thickness * 0.5;
        let pad = half_t + 2.0;

        let (mut x_min, mut x_max) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut y_min, mut y_max) = (f32::INFINITY, f32::NEG_INFINITY);
        for &(x, y) in pts {
            x_min = x_min.min(x);
            x_max = x_max.max(x);
            y_min = y_min.min(y);
            y_max = y_max.max(y);
        }

        let min_x = ((x_min - pad).floor() as i32).max(0);
        let max_x = ((x_max + pad).ceil() as i32).min(self.width as i32);
        let min_y = ((y_min - pad).floor() as i32).max(0);
        let max_y = ((y_max + pad).ceil() as i32).min(self.height as i32);

        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            for x in min_x..max_x {
                let px = x as f32 + 0.5;
                let mut best = f32::INFINITY;
                for seg in pts.windows(2) {
                    best = best.min(point_to_segment_dist(
                        px, py, seg[0].0, seg[0].1, seg[1].0, seg[1].1,
                    ));
                }
                let d = best - half_t;
                if d < 0.75 {
                    let cov = (0.75 - d) / 1.5;
                    self.blend_pixel(x, y, c, cov);
                }
            }
        }
    }
}

#[inline]
fn point_to_segment_dist(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let vx = x1 - x0;
    let vy = y1 - y0;
    let len_sq = vx * vx + vy * vy;
    let t = if len_sq > 1e-6 {
        (((px - x0) * vx + (py - y0) * vy) / len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - (x0 + vx * t)).hypot(py - (y0 + vy * t))
}

/// Exact signed distance to a closed polygon (`< 0` inside, `> 0` outside).
fn sd_polygon(pts: &[(f32, f32)], px: f32, py: f32) -> f32 {
    let n = pts.len();
    let mut min_dist = f32::INFINITY;
    let mut inside = false;

    for i in 0..n {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % n];

        min_dist = min_dist.min(point_to_segment_dist(px, py, x0, y0, x1, y1));

        let cond = (y0 > py) != (y1 > py);
        if cond {
            let x_intersect = x0 + (py - y0) * (x1 - x0) / (y1 - y0);
            if px < x_intersect {
                inside = !inside;
            }
        }
    }

    if inside { -min_dist } else { min_dist }
}

fn push_arc(
    pts: &mut Vec<(f32, f32)>,
    cx: f32,
    cy: f32,
    r: f32,
    start_rad: f32,
    end_rad: f32,
    steps: usize,
) {
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let a = start_rad + (end_rad - start_rad) * t;
        pts.push((cx + r * a.cos(), cy + r * a.sin()));
    }
}

fn push_cubic_bezier(
    pts: &mut Vec<(f32, f32)>,
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    steps: usize,
) {
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let u = 1.0 - t;
        let x =
            u * u * u * p0.0 + 3.0 * u * u * t * p1.0 + 3.0 * u * t * t * p2.0 + t * t * t * p3.0;
        let y =
            u * u * u * p0.1 + 3.0 * u * u * t * p1.1 + 3.0 * u * t * t * p2.1 + t * t * t * p3.1;
        pts.push((x, y));
    }
}

/// Samples the exact sleek ~1.85:1 D6 VR visor outline (matching `assets/app.ico`)
/// into a closed polygon in normalized pixel coordinates.
fn sample_sleek_visor_polygon(left: f32, top: f32, right: f32, bottom: f32) -> Vec<(f32, f32)> {
    let w = right - left;
    let h = bottom - top;
    let cx = (left + right) * 0.5;
    let rt = h * 0.31;
    let rb = h * 0.29;
    let nose_half_w = w * 0.155;
    let nose_peak_y = bottom - h * 0.285;

    let mut pts = Vec::with_capacity(72);

    // Top-left -> top-right -> bottom-right arcs
    push_arc(
        &mut pts,
        left + rt,
        top + rt,
        rt,
        std::f32::consts::PI,
        std::f32::consts::PI * 1.5,
        8,
    );
    push_arc(
        &mut pts,
        right - rt,
        top + rt,
        rt,
        std::f32::consts::PI * 1.5,
        std::f32::consts::TAU,
        8,
    );
    push_arc(
        &mut pts,
        right - rb,
        bottom - rb,
        rb,
        0.0,
        std::f32::consts::FRAC_PI_2,
        8,
    );

    // Smooth cubic-Bezier nose bridge arch
    push_cubic_bezier(
        &mut pts,
        (cx + nose_half_w, bottom),
        (cx + nose_half_w * 0.48, bottom),
        (cx + nose_half_w * 0.40, nose_peak_y),
        (cx, nose_peak_y),
        10,
    );
    push_cubic_bezier(
        &mut pts,
        (cx, nose_peak_y),
        (cx - nose_half_w * 0.40, nose_peak_y),
        (cx - nose_half_w * 0.48, bottom),
        (cx - nose_half_w, bottom),
        10,
    );

    // Bottom-left arc closing back to top-left
    push_arc(
        &mut pts,
        left + rb,
        bottom - rb,
        rb,
        std::f32::consts::FRAC_PI_2,
        std::f32::consts::PI,
        8,
    );

    pts
}

#[inline]
fn premul(c: Rgba) -> (u8, u8, u8, u8) {
    let a = u32::from(c.a);
    let r = (u32::from(c.r) * a + 127) / 255;
    let g = (u32::from(c.g) * a + 127) / 255;
    let b = (u32::from(c.b) * a + 127) / 255;
    (b as u8, g as u8, r as u8, c.a)
}

#[inline]
fn sd_rounded_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - hx + r;
    let qy = py.abs() - hy + r;
    let out = qx.max(0.0).hypot(qy.max(0.0));
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

/// Maps any point near a rounded rectangle's boundary onto its exact clockwise
/// normalized perimeter coordinate `s ∈ [0.0, 1.0)` starting at the top-left
/// straight edge (top -> right -> bottom -> left).
#[inline]
fn rounded_rect_perimeter_param(
    px: f32,
    py: f32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    r: f32,
) -> f32 {
    let sw = (x1 - x0 - 2.0 * r).max(0.0);
    let sh = (y1 - y0 - 2.0 * r).max(0.0);
    let al = std::f32::consts::FRAC_PI_2 * r;
    let total = (2.0 * sw + 2.0 * sh + 4.0 * al).max(1e-4);

    let ix0 = x0 + r;
    let ix1 = x1 - r;
    let iy0 = y0 + r;
    let iy1 = y1 - r;

    let dist = if px >= ix1 && py <= iy0 {
        // Top-right corner: atan2 in [-pi/2, 0]
        let a = (py - iy0)
            .atan2(px - ix1)
            .clamp(-std::f32::consts::FRAC_PI_2, 0.0);
        sw + (a + std::f32::consts::FRAC_PI_2) * r
    } else if px >= ix1 && py >= iy1 {
        // Bottom-right corner: atan2 in [0, pi/2]
        let a = (py - iy1)
            .atan2(px - ix1)
            .clamp(0.0, std::f32::consts::FRAC_PI_2);
        sw + al + sh + a * r
    } else if px <= ix0 && py >= iy1 {
        // Bottom-left corner: atan2 in [pi/2, pi]
        let a = (py - iy1)
            .atan2(px - ix0)
            .clamp(std::f32::consts::FRAC_PI_2, std::f32::consts::PI);
        2.0 * sw + 2.0 * al + sh + (a - std::f32::consts::FRAC_PI_2) * r
    } else if px <= ix0 && py <= iy0 {
        // Top-left corner: atan2 in [-pi, -pi/2]
        let mut a = (py - iy0).atan2(px - ix0);
        if a > 0.0 {
            a -= std::f32::consts::TAU;
        }
        let a = a.clamp(-std::f32::consts::PI, -std::f32::consts::FRAC_PI_2);
        2.0 * sw + 3.0 * al + 2.0 * sh + (a + std::f32::consts::PI) * r
    } else {
        // Straight side: pick closest of the 4 edges
        let dt = (py - y0).abs();
        let db = (py - y1).abs();
        let dl = (px - x0).abs();
        let dr = (px - x1).abs();
        if dt <= db && dt <= dl && dt <= dr {
            (px - ix0).clamp(0.0, sw)
        } else if dr <= dl && dr <= db {
            sw + al + (py - iy0).clamp(0.0, sh)
        } else if db <= dl {
            sw + 2.0 * al + sh + (ix1 - px).clamp(0.0, sw)
        } else {
            2.0 * sw + 3.0 * al + sh + (iy1 - py).clamp(0.0, sh)
        }
    };

    (dist / total).rem_euclid(1.0)
}

/// Padding around detected QR modules for the clear cutout hole in `SelectingOverlay`.
const QR_CUTOUT_PAD_DIP: f32 = 6.0;
/// Breathing gap separating the cutout mask edge from the floating green border ring
/// (mirrors the preview's outward offset so the ring floats cleanly instead of sitting
/// glued directly onto the mask cutout seam).
const QR_BORDER_OUTSET_DIP: f32 = 6.0;
/// Total padding from detected QR modules to the floating border ring centerline,
/// shared by `SelectingOverlay` and `CastingFrame` so clicking Cast morphs in place.
pub const QR_BORDER_PAD_DIP: f32 = QR_CUTOUT_PAD_DIP + QR_BORDER_OUTSET_DIP;
/// Corner radius of the clear cutout hole in `SelectingOverlay` (DIP).
const QR_CUTOUT_RADIUS_DIP: f32 = 9.0;
/// Concentric corner radius of the floating border ring (`cutout_r + outset`, DIP).
pub const QR_BORDER_RADIUS_DIP: f32 = QR_CUTOUT_RADIUS_DIP + QR_BORDER_OUTSET_DIP;

/// Shared top-right corner anchor (in screen coordinates) used by BOTH the
/// selecting-mode Cast button and the casting-mode Close badge so clicking Cast
/// seamlessly morphs the button in place without shifting under the cursor.
pub fn qr_corner_button_center(
    qr_rect: ScreenRect,
    monitor_rect: ScreenRect,
    dpi_scale: f32,
) -> (f32, f32) {
    let margin = (26.0 * dpi_scale).round();
    let corner_offset = (QR_BORDER_PAD_DIP - 2.5) * dpi_scale;
    let raw_x = qr_rect.right as f32 + corner_offset;
    let raw_y = qr_rect.top as f32 - corner_offset;
    let min_x = monitor_rect.left as f32 + margin;
    let max_x = (monitor_rect.right as f32 - margin).max(min_x);
    let min_y = monitor_rect.top as f32 + margin;
    let max_y = (monitor_rect.bottom as f32 - margin).max(min_y);
    (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
}

#[derive(Debug, Clone, Copy)]
pub struct OverlayQrItem {
    pub local_rect: ScreenRect,
    pub hit_pad: i32,
    pub button_center: (f32, f32),
    pub button_radius: f32,
}

impl OverlayQrItem {
    pub fn from_screen_rect(
        screen_rect: ScreenRect,
        monitor_rect: ScreenRect,
        dpi_scale: f32,
    ) -> Self {
        let local_rect = ScreenRect {
            left: screen_rect.left - monitor_rect.left,
            top: screen_rect.top - monitor_rect.top,
            right: screen_rect.right - monitor_rect.left,
            bottom: screen_rect.bottom - monitor_rect.top,
        };
        let hit_pad = (QR_BORDER_PAD_DIP * dpi_scale).round() as i32 + 2;
        let (scx, scy) = qr_corner_button_center(screen_rect, monitor_rect, dpi_scale);
        let button_center = (
            scx - monitor_rect.left as f32,
            scy - monitor_rect.top as f32,
        );
        let button_radius = (17.5 * dpi_scale).clamp(15.0, 48.0);

        Self {
            local_rect,
            hit_pad,
            button_center,
            button_radius,
        }
    }

    pub fn hit_button(&self, x: i32, y: i32) -> bool {
        self.button_dist_sq(x, y) <= (self.button_radius + 5.0).powi(2)
    }

    pub fn button_dist_sq(&self, x: i32, y: i32) -> f32 {
        let dx = x as f32 - self.button_center.0;
        let dy = y as f32 - self.button_center.1;
        dx * dx + dy * dy
    }

    pub fn hit_inner(&self, x: i32, y: i32) -> bool {
        self.local_rect.contains(x, y)
    }

    pub fn hit_expanded(&self, x: i32, y: i32) -> bool {
        let pad = self.hit_pad;
        let expanded = ScreenRect {
            left: self.local_rect.left - pad,
            top: self.local_rect.top - pad,
            right: self.local_rect.right + pad,
            bottom: self.local_rect.bottom + pad,
        };
        expanded.contains(x, y)
    }

    fn body_center_dist_sq(&self, x: i32, y: i32) -> i64 {
        let (cx, cy) = self.local_rect.center();
        let dx = i64::from(x - cx);
        let dy = i64::from(y - cy);
        dx * dx + dy * dy
    }
}

/// Prioritized hit-test for `SelectingOverlay` when detected codes overlap:
/// 1. Circular Cast buttons (Z-Layer 2, strictly above every ring/frame).
/// 2. Direct code interiors (`local_rect`).
/// 3. Expanded ring/frame padding (`hit_pad`).
///
/// Within each tier, `preferred` (currently hovered item) wins when still hit
/// to match its elevated visual Z-order and prevent cursor boundary flicker.
pub fn hit_test_selecting_items(
    items: &[OverlayQrItem],
    x: i32,
    y: i32,
    preferred: Option<usize>,
) -> Option<usize> {
    if let Some(p) = preferred
        && items.get(p).is_some_and(|item| item.hit_button(x, y))
    {
        return Some(p);
    }

    let mut best_btn: Option<(usize, f32)> = None;
    for (idx, item) in items.iter().enumerate() {
        if item.hit_button(x, y) {
            let d = item.button_dist_sq(x, y);
            if best_btn.is_none_or(|(_, bd)| d <= bd) {
                best_btn = Some((idx, d));
            }
        }
    }
    if let Some((idx, _)) = best_btn {
        return Some(idx);
    }

    if let Some(p) = preferred
        && items.get(p).is_some_and(|item| item.hit_inner(x, y))
    {
        return Some(p);
    }

    let mut best_inner: Option<(usize, i64)> = None;
    for (idx, item) in items.iter().enumerate() {
        if item.hit_inner(x, y) {
            let d = item.body_center_dist_sq(x, y);
            if best_inner.is_none_or(|(_, bd)| d < bd) {
                best_inner = Some((idx, d));
            }
        }
    }
    if let Some((idx, _)) = best_inner {
        return Some(idx);
    }

    if let Some(p) = preferred
        && items.get(p).is_some_and(|item| item.hit_expanded(x, y))
    {
        return Some(p);
    }

    let mut best_exp: Option<(usize, i64)> = None;
    for (idx, item) in items.iter().enumerate() {
        if item.hit_expanded(x, y) {
            let d = item.body_center_dist_sq(x, y);
            if best_exp.is_none_or(|(_, bd)| d < bd) {
                best_exp = Some((idx, d));
            }
        }
    }
    best_exp.map(|(idx, _)| idx)
}

// Balanced flat saturated green palette (Hue ~146°, between cool emerald & lime; no gradients)
const ACCENT_GREEN_IDLE: Rgba = Rgba::new(28, 196, 102, 255); // #1CC466 (triangle, ring, tray)
const ACCENT_GREEN_HOVER: Rgba = Rgba::new(23, 179, 90, 252); // #17B35A (flat hover fill)
const ACCENT_GREEN_PRESS: Rgba = Rgba::new(19, 154, 77, 252); // #139A4D (flat press fill)
const CARBON_DISC_BG: Rgba = Rgba::new(28, 28, 28, 246); // #1C1C1C pure flat Carbon

/// Visual transition state for a single detected QR item in `SelectingOverlay`.
#[derive(Debug, Clone, Copy, Default)]
pub struct QrItemAnim {
    pub hover_t: f32,
    pub press_t: f32,
}

/// Builds the static dimmed backdrop with clear hit-test-safe QR cutouts once
/// when `SelectingOverlay` opens so hover/press animation ticks only re-shade
/// the local QR bounding regions instead of re-clearing the whole monitor.
pub fn build_selecting_backdrop(
    width: usize,
    height: usize,
    items: &[OverlayQrItem],
    dpi_scale: f32,
) -> Surface {
    let mut surface = Surface::new(width, height);
    surface.clear(Rgba::new(7, 10, 16, 134));

    let pad = (QR_CUTOUT_PAD_DIP * dpi_scale).round();
    let corner_r = QR_CUTOUT_RADIUS_DIP * dpi_scale;

    for item in items {
        let x0 = item.local_rect.left as f32 - pad;
        let y0 = item.local_rect.top as f32 - pad;
        let x1 = item.local_rect.right as f32 + pad;
        let y1 = item.local_rect.bottom as f32 + pad;
        surface.punch_out_rounded_rect(x0, y0, x1, y1, corner_r);
    }

    surface
}

/// Returns the local pixel rectangle touched by a single QR item's glow ring
/// and top-right circular Cast button (for fast dirty-region restoration).
pub fn selecting_item_dirty_bounds(
    item: &OverlayQrItem,
    width: usize,
    height: usize,
    dpi_scale: f32,
) -> ScreenRect {
    let pad = (QR_BORDER_PAD_DIP * dpi_scale).round();
    let glow_pad = (18.0 * dpi_scale).ceil();
    let btn_pad = item.button_radius * 1.15 + 14.0 * dpi_scale;

    let left = ((item.local_rect.left as f32 - pad - glow_pad)
        .min(item.button_center.0 - btn_pad)
        .floor() as i32)
        .max(0);
    let top = ((item.local_rect.top as f32 - pad - glow_pad)
        .min(item.button_center.1 - btn_pad)
        .floor() as i32)
        .max(0);
    let right = ((item.local_rect.right as f32 + pad + glow_pad)
        .max(item.button_center.0 + btn_pad)
        .ceil() as i32)
        .min(width as i32);
    let bottom = ((item.local_rect.bottom as f32 + pad + glow_pad)
        .max(item.button_center.1 + btn_pad)
        .ceil() as i32)
        .min(height as i32);

    ScreenRect {
        left,
        top,
        right,
        bottom,
    }
}

/// Copies a rectangular region from `src` into `dst` (same dimensions).
pub fn copy_surface_rect(dst: &mut Surface, src: &Surface, rect: ScreenRect) {
    let l = rect.left.max(0) as usize;
    let t = rect.top.max(0) as usize;
    let r = (rect.right.min(dst.width as i32) as usize).min(src.width);
    let b = (rect.bottom.min(dst.height as i32) as usize).min(src.height);
    if l >= r || t >= b {
        return;
    }
    let row_bytes = (r - l) * 4;
    for y in t..b {
        let off = (y * dst.width + l) * 4;
        dst.bgra[off..off + row_bytes].copy_from_slice(&src.bgra[off..off + row_bytes]);
    }
}

/// Computes the transitive closure of `dirty_bounds` intersecting any seed index.
///
/// Restoring every item in the closed cluster back to `backdrop` and redrawing
/// all of them in Z-layered order guarantees bit-exact output with zero
/// neighbor truncation and zero alpha double-blending, while avoiding full-screen
/// redraws for unrelated distant codes.
pub fn expand_dirty_cluster(dirty_bounds: &[ScreenRect], seeds: &[usize]) -> Vec<usize> {
    let n = dirty_bounds.len();
    let mut visited = vec![false; n];
    let mut queue = Vec::with_capacity(seeds.len());

    for &seed in seeds {
        if seed < n && !visited[seed] {
            visited[seed] = true;
            queue.push(seed);
        }
    }

    let mut head = 0usize;
    while head < queue.len() {
        let cur = queue[head];
        head += 1;
        let cur_rect = dirty_bounds[cur];
        for (other, &other_rect) in dirty_bounds.iter().enumerate() {
            if !visited[other] && cur_rect.intersects(other_rect) {
                visited[other] = true;
                queue.push(other);
            }
        }
    }

    queue.sort_unstable();
    queue
}

/// Draws Z-Layer 1 for a single selecting item: its H1 luminous bloom and ring.
pub fn draw_selecting_qr_ring(
    surface: &mut Surface,
    item: &OverlayQrItem,
    anim: QrItemAnim,
    dpi_scale: f32,
) {
    let pad = (QR_BORDER_PAD_DIP * dpi_scale).round();
    let corner_r = QR_BORDER_RADIUS_DIP * dpi_scale;
    let ht = anim.hover_t.clamp(0.0, 1.0);

    let x0 = item.local_rect.left as f32 - pad;
    let y0 = item.local_rect.top as f32 - pad;
    let x1 = item.local_rect.right as f32 + pad;
    let y1 = item.local_rect.bottom as f32 + pad;

    // H1 smooth quadratic outer luminous bloom
    let glow_spread = lerp_f32(7.5, 11.5, ht) * dpi_scale;
    let glow_alpha = lerp_f32(56.0, 122.0, ht).round() as u8;
    surface.draw_soft_rounded_rect_glow(
        x0,
        y0,
        x1,
        y1,
        corner_r,
        glow_spread,
        Rgba::new(
            ACCENT_GREEN_IDLE.r,
            ACCENT_GREEN_IDLE.g,
            ACCENT_GREEN_IDLE.b,
            glow_alpha,
        ),
    );

    // Crisp H1 luminous ring
    let ring_alpha = lerp_f32(205.0, 255.0, ht).round() as u8;
    let ring_w = lerp_f32(1.8, 2.25, ht) * dpi_scale;
    surface.stroke_rounded_rect(
        x0,
        y0,
        x1,
        y1,
        corner_r,
        ring_w.max(1.6),
        Rgba::new(
            ACCENT_GREEN_IDLE.r,
            ACCENT_GREEN_IDLE.g,
            ACCENT_GREEN_IDLE.b,
            ring_alpha,
        ),
    );
}

/// Draws Z-Layer 2 for a single selecting item: its top-right circular Cast button.
pub fn draw_selecting_qr_button(
    surface: &mut Surface,
    item: &OverlayQrItem,
    anim: QrItemAnim,
    dpi_scale: f32,
) {
    let ht = anim.hover_t.clamp(0.0, 1.0);
    let pt = anim.press_t.clamp(0.0, 1.0);

    // Top-right circular Cast button (flat colors smoothly cross-fading on hover/press)
    let (cx, cy) = item.button_center;
    let hover_scale = lerp_f32(1.0, 1.06, ht);
    let scale = lerp_f32(hover_scale, 0.94, pt);
    let r = item.button_radius * scale;

    surface.draw_soft_circle_shadow(cx, cy + 2.0 * dpi_scale, r, 7.5 * dpi_scale, 138);

    let hover_fill = lerp_rgba(CARBON_DISC_BG, ACCENT_GREEN_HOVER, ht);
    let fill = lerp_rgba(hover_fill, ACCENT_GREEN_PRESS, pt);

    let idle_rim = Rgba::new(
        ACCENT_GREEN_IDLE.r,
        ACCENT_GREEN_IDLE.g,
        ACCENT_GREEN_IDLE.b,
        235,
    );
    let hover_rim = Rgba::new(255, 255, 255, 225);
    let rim_color = lerp_rgba(idle_rim, hover_rim, ht.max(pt));
    let rim_w = (lerp_f32(1.6, 1.4, ht.max(pt)) * dpi_scale).max(1.2);
    let tri_color = lerp_rgba(ACCENT_GREEN_IDLE, Rgba::new(255, 255, 255, 255), ht.max(pt));

    surface.fill_circle(cx, cy, r, fill);
    surface.stroke_circle(cx, cy, r - rim_w * 0.5, rim_w, rim_color);

    draw_airplay_cast_icon(
        surface,
        cx,
        cy,
        r * 0.56,
        dpi_scale,
        Rgba::new(255, 255, 255, 255),
        tri_color,
    );
}

/// Draws the specified subset of selecting items in strict 2-pass Z order:
/// 1. All luminous rings (with `top_idx` painted last among rings).
/// 2. All circular Cast buttons (strictly above every ring, with `top_idx` last).
pub fn draw_selecting_items_layered(
    surface: &mut Surface,
    items: &[OverlayQrItem],
    anims: &[QrItemAnim],
    indices: &[usize],
    top_idx: Option<usize>,
    dpi_scale: f32,
) {
    let mut top_present = false;
    for &idx in indices {
        if Some(idx) == top_idx {
            top_present = true;
            continue;
        }
        draw_selecting_qr_ring(surface, &items[idx], anims[idx], dpi_scale);
    }
    if top_present && let Some(top) = top_idx {
        draw_selecting_qr_ring(surface, &items[top], anims[top], dpi_scale);
    }

    for &idx in indices {
        if Some(idx) == top_idx {
            continue;
        }
        draw_selecting_qr_button(surface, &items[idx], anims[idx], dpi_scale);
    }
    if top_present && let Some(top) = top_idx {
        draw_selecting_qr_button(surface, &items[top], anims[top], dpi_scale);
    }
}

/// Renders the full-screen QR selection overlay in a single pass (used by unit tests).
#[cfg_attr(not(test), allow(dead_code))]
pub fn render_selecting_overlay(
    width: usize,
    height: usize,
    items: &[OverlayQrItem],
    hovered: Option<usize>,
    pressed: Option<usize>,
    dpi_scale: f32,
) -> Surface {
    let mut surface = build_selecting_backdrop(width, height, items, dpi_scale);
    let anims: Vec<QrItemAnim> = (0..items.len())
        .map(|idx| QrItemAnim {
            hover_t: if hovered == Some(idx) { 1.0 } else { 0.0 },
            press_t: if pressed == Some(idx) { 1.0 } else { 0.0 },
        })
        .collect();
    let all_indices: Vec<usize> = (0..items.len()).collect();
    let top_idx = pressed.or(hovered);
    draw_selecting_items_layered(
        &mut surface,
        items,
        &anims,
        &all_indices,
        top_idx,
        dpi_scale,
    );
    surface
}

/// Draws the clean H3 AirPlay-style screen projection icon: an open-bottom
/// rounded display frame with a solid centered upward projection triangle
/// whose corners are softly rounded (~1.5 DIP).
fn draw_airplay_cast_icon(
    surface: &mut Surface,
    cx: f32,
    cy: f32,
    s: f32,
    dpi_scale: f32,
    frame_color: Rgba,
    tri_color: Rgba,
) {
    let stroke = (s * 0.165).max(1.65);
    let x0 = cx - s * 0.84;
    let y0 = cy - s * 0.66;
    let x1 = cx + s * 0.84;
    let y1 = cy + s * 0.42;

    surface.stroke_open_bottom_rounded_rect(
        x0,
        y0,
        x1,
        y1,
        s * 0.20,
        s * 0.45,
        stroke,
        frame_color,
    );

    surface.fill_rounded_triangle(
        cx,
        cy + s * 0.04,
        cx + s * 0.48,
        cy + s * 0.74,
        cx - s * 0.48,
        cy + s * 0.74,
        (1.5 * dpi_scale).min(s * 0.22),
        tri_color,
    );
}

const CAST_BG: Rgba = Rgba::new(14, 17, 23, 255);

/// Paints (or updates in-place) the centered white QR card + drop shadow into an
/// existing full-screen cast `surface` with zero heap allocations.
///
/// Returns `(card_dirty_rect, redraw_rect)`:
/// - `card_dirty_rect`: bounding box of the newly painted card + drop shadow
///   (pass this back as `prev_dirty` on the next update).
/// - `redraw_rect`: union of `prev_dirty` and `card_dirty_rect` — the exact
///   dirty sub-rectangle that changed and needs blitting to the window.
pub fn paint_cast_qr_card(
    surface: &mut Surface,
    matrix: &QrMatrix,
    target_qr_px: usize,
    prev_dirty: Option<ScreenRect>,
) -> (ScreenRect, ScreenRect) {
    let width = surface.width;
    let height = surface.height;
    let min_dim = width.min(height);
    let max_card = ((min_dim as f32) * 0.72).floor() as usize;
    let max_qr_px = ((max_card as f32) * 0.80).floor() as usize;
    let desired_qr_px = target_qr_px.clamp(120, max_qr_px.max(120));

    // Strict integer pixel scaling per module so every edge is razor sharp.
    let module_px =
        ((desired_qr_px as f32 / matrix.modules_per_side as f32).round() as usize).max(2);
    let qr_px = (matrix.modules_per_side * module_px).min(max_qr_px.max(matrix.modules_per_side));
    let actual_module_px = (qr_px / matrix.modules_per_side).max(2);
    let actual_qr_px = matrix.modules_per_side * actual_module_px;

    let quiet_px = (actual_module_px * 4).max(18);
    let card_size = (actual_qr_px + quiet_px * 2).min(min_dim.saturating_sub(16));
    let card_x = (width.saturating_sub(card_size)) / 2;
    let card_y = (height.saturating_sub(card_size)) / 2;
    let radius = ((card_size as f32) * 0.055).clamp(12.0, 24.0);

    let new_dirty = ScreenRect {
        left: (card_x as i32 - 8).max(0),
        top: (card_y as i32 - 5).max(0),
        right: ((card_x + card_size) as i32 + 8).min(width as i32),
        bottom: ((card_y + card_size) as i32 + 12).min(height as i32),
    };
    let redraw_rect = match prev_dirty {
        Some(prev) => prev.union(new_dirty),
        None => new_dirty,
    };

    // Reset only the changed card area to the matte backdrop (skipping the rest
    // of the 2880x1920 surface for sub-millisecond animated QR updates).
    if prev_dirty.is_some() {
        surface.fill_rect_opaque(
            redraw_rect.left,
            redraw_rect.top,
            redraw_rect.right,
            redraw_rect.bottom,
            CAST_BG,
        );
    }

    // Subtle elevation halo behind the white QR card
    surface.fill_rounded_rect(
        card_x as f32 - 6.0,
        card_y as f32 - 3.0,
        (card_x + card_size) as f32 + 6.0,
        (card_y + card_size) as f32 + 10.0,
        radius + 5.0,
        Rgba::new(0, 0, 0, 110),
    );

    surface.fill_rounded_rect(
        card_x as f32,
        card_y as f32,
        (card_x + card_size) as f32,
        (card_y + card_size) as f32,
        radius,
        Rgba::new(255, 255, 255, 255),
    );

    let qr_x0 = (width.saturating_sub(actual_qr_px)) / 2;
    let qr_y0 = (height.saturating_sub(actual_qr_px)) / 2;

    let black = Rgba::new(0, 0, 0, 255);
    for my in 0..matrix.modules_per_side {
        for mx in 0..matrix.modules_per_side {
            if matrix.is_dark(mx, my) {
                let px0 = (qr_x0 + mx * actual_module_px) as i32;
                let py0 = (qr_y0 + my * actual_module_px) as i32;
                surface.fill_rect_opaque(
                    px0,
                    py0,
                    px0 + actual_module_px as i32,
                    py0 + actual_module_px as i32,
                    black,
                );
            }
        }
    }

    (new_dirty, redraw_rect)
}

/// Renders the full-screen Surface QR cast surface: deep neutral matte backdrop
/// with a centered white QR card sized to match `target_qr_px` (preserving the
/// original on-screen QR size so it is convenient up close without being
/// readable from across the room) and integer-scaled razor-sharp QR modules.
pub fn render_cast_surface(
    width: usize,
    height: usize,
    matrix: &QrMatrix,
    target_qr_px: usize,
) -> (Surface, ScreenRect) {
    let mut surface = Surface::new(width, height);
    surface.clear(CAST_BG);
    let (card_dirty, _) = paint_cast_qr_card(&mut surface, matrix, target_qr_px, None);
    (surface, card_dirty)
}

/// Paints (or updates in-place) a captured visual code image (e.g. WeChat Mini
/// Program code / 葵花码) onto a centered rounded card inside `surface` with
/// crisp bilinear scaling and automatic light/dark card background matching.
pub fn paint_cast_image_card(
    surface: &mut Surface,
    image: &CapturedBgra,
    target_code_px: usize,
    prev_dirty: Option<ScreenRect>,
) -> (ScreenRect, ScreenRect) {
    let width = surface.width;
    let height = surface.height;
    let min_dim = width.min(height);
    let max_card = ((min_dim as f32) * 0.72).floor() as usize;
    let max_code_px = ((max_card as f32) * 0.84).floor() as usize;
    let desired_side = target_code_px.clamp(120, max_code_px.max(120));

    let src_w = image.width.max(1);
    let src_h = image.height.max(1);
    let max_src = src_w.max(src_h) as f32;
    let dst_w = ((src_w as f32 / max_src) * desired_side as f32)
        .round()
        .clamp(64.0, max_code_px.max(64) as f32) as usize;
    let dst_h = ((src_h as f32 / max_src) * desired_side as f32)
        .round()
        .clamp(64.0, max_code_px.max(64) as f32) as usize;

    let pad = ((dst_w.max(dst_h) as f32) * 0.075)
        .round()
        .clamp(12.0, 28.0) as usize;
    let card_w = (dst_w + pad * 2).min(width.saturating_sub(16));
    let card_h = (dst_h + pad * 2).min(height.saturating_sub(16));
    let card_x = (width.saturating_sub(card_w)) / 2;
    let card_y = (height.saturating_sub(card_h)) / 2;
    let radius = ((card_w.min(card_h) as f32) * 0.055).clamp(12.0, 24.0);

    let new_dirty = ScreenRect {
        left: (card_x as i32 - 8).max(0),
        top: (card_y as i32 - 5).max(0),
        right: ((card_x + card_w) as i32 + 8).min(width as i32),
        bottom: ((card_y + card_h) as i32 + 12).min(height as i32),
    };
    let redraw_rect = match prev_dirty {
        Some(prev) => prev.union(new_dirty),
        None => new_dirty,
    };

    if prev_dirty.is_some() {
        surface.fill_rect_opaque(
            redraw_rect.left,
            redraw_rect.top,
            redraw_rect.right,
            redraw_rect.bottom,
            CAST_BG,
        );
    }

    // Match card fill to the cropped code's outer corners so light codes sit on
    // a clean white card while dark-mode inverted codes blend without a harsh seam.
    let card_fill = sample_crop_corner_bg(image);

    surface.fill_rounded_rect(
        card_x as f32 - 6.0,
        card_y as f32 - 3.0,
        (card_x + card_w) as f32 + 6.0,
        (card_y + card_h) as f32 + 10.0,
        radius + 5.0,
        Rgba::new(0, 0, 0, 110),
    );
    surface.fill_rounded_rect(
        card_x as f32,
        card_y as f32,
        (card_x + card_w) as f32,
        (card_y + card_h) as f32,
        radius,
        card_fill,
    );

    let img_x0 = (width.saturating_sub(dst_w)) / 2;
    let img_y0 = (height.saturating_sub(dst_h)) / 2;
    blit_bgra_bilinear(surface, image, img_x0, img_y0, dst_w, dst_h);

    (new_dirty, redraw_rect)
}

pub fn render_cast_image_surface(
    width: usize,
    height: usize,
    image: &CapturedBgra,
    target_code_px: usize,
) -> (Surface, ScreenRect) {
    let mut surface = Surface::new(width, height);
    surface.clear(CAST_BG);
    let (card_dirty, _) = paint_cast_image_card(&mut surface, image, target_code_px, None);
    (surface, card_dirty)
}

fn sample_crop_corner_bg(image: &CapturedBgra) -> Rgba {
    if image.width == 0 || image.height == 0 || image.bgra.len() < image.width * image.height * 4 {
        return Rgba::new(255, 255, 255, 255);
    }
    let w = image.width;
    let h = image.height;
    let inset = (w.min(h) / 40).min(4);
    let coords = [
        (inset, inset),
        (w - 1 - inset, inset),
        (inset, h - 1 - inset),
        (w - 1 - inset, h - 1 - inset),
    ];
    let mut sum_r = 0u32;
    let mut sum_g = 0u32;
    let mut sum_b = 0u32;
    for (x, y) in coords {
        let idx = (y * w + x) * 4;
        sum_b += u32::from(image.bgra[idx]);
        sum_g += u32::from(image.bgra[idx + 1]);
        sum_r += u32::from(image.bgra[idx + 2]);
    }
    let r = (sum_r / 4) as u8;
    let g = (sum_g / 4) as u8;
    let b = (sum_b / 4) as u8;
    let luma = (77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b)) >> 8;
    if luma >= 195 {
        Rgba::new(255, 255, 255, 255)
    } else {
        Rgba::new(r, g, b, 255)
    }
}

fn blit_bgra_bilinear(
    surface: &mut Surface,
    src: &CapturedBgra,
    dst_x0: usize,
    dst_y0: usize,
    dst_w: usize,
    dst_h: usize,
) {
    if src.width == 0
        || src.height == 0
        || dst_w == 0
        || dst_h == 0
        || src.bgra.len() < src.width * src.height * 4
    {
        return;
    }

    let sw = src.width as f32;
    let sh = src.height as f32;
    let max_sx = src.width - 1;
    let max_sy = src.height - 1;

    for dy in 0..dst_h {
        let out_y = dst_y0 + dy;
        if out_y >= surface.height {
            break;
        }
        let fy = (((dy as f32 + 0.5) * sh / dst_h as f32) - 0.5).clamp(0.0, max_sy as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(max_sy);
        let wy = fy - y0 as f32;
        let inv_wy = 1.0 - wy;

        let row0 = y0 * src.width;
        let row1 = y1 * src.width;
        let dst_row = out_y * surface.width;

        for dx in 0..dst_w {
            let out_x = dst_x0 + dx;
            if out_x >= surface.width {
                break;
            }
            let fx = (((dx as f32 + 0.5) * sw / dst_w as f32) - 0.5).clamp(0.0, max_sx as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(max_sx);
            let wx = fx - x0 as f32;
            let inv_wx = 1.0 - wx;

            let i00 = (row0 + x0) * 4;
            let i10 = (row0 + x1) * 4;
            let i01 = (row1 + x0) * 4;
            let i11 = (row1 + x1) * 4;

            let w00 = inv_wx * inv_wy;
            let w10 = wx * inv_wy;
            let w01 = inv_wx * wy;
            let w11 = wx * wy;

            let out = (dst_row + out_x) * 4;
            for c in 0..3 {
                let v = f32::from(src.bgra[i00 + c]) * w00
                    + f32::from(src.bgra[i10 + c]) * w10
                    + f32::from(src.bgra[i01 + c]) * w01
                    + f32::from(src.bgra[i11 + c]) * w11;
                surface.bgra[out + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            surface.bgra[out + 3] = 255;
        }
    }
}

/// Renders the A1 "Orbiting Comet Sweep" animated border around an actively
/// cast QR code into `surface` (reused across ticks for zero per-frame heap
/// allocation). `intro_t` (`0.0 -> 1.0`) smoothly transitions from the bright
/// full Selecting highlight ring into the calm base ring + orbiting comet.
pub fn render_casting_border_frame(
    surface: &mut Surface,
    border_inset: f32,
    phase: f32,
    intro_t: f32,
    dpi_scale: f32,
) {
    surface.bgra.fill(0);

    let w = surface.width as f32;
    let h = surface.height as f32;
    let x0 = border_inset;
    let y0 = border_inset;
    let x1 = (w - border_inset).max(x0 + 4.0);
    let y1 = (h - border_inset).max(y0 + 4.0);
    let cx = (x0 + x1) * 0.5;
    let cy = (y0 + y1) * 0.5;
    let hx = (x1 - x0) * 0.5;
    let hy = (y1 - y0) * 0.5;
    let r = (QR_BORDER_RADIUS_DIP * dpi_scale).min(hx).min(hy);

    let intro = ease_out_cubic(intro_t);
    let base_alpha = lerp_f32(0.95, 0.38, intro);
    let base_glow_alpha = lerp_f32(0.36, 0.0, intro);
    let comet_weight = intro;

    let base_half_t = (lerp_f32(1.1, 0.9, intro) * dpi_scale).max(0.8);
    let comet_half_t = (1.2 * dpi_scale).max(1.05);
    let glow_spread = 9.0 * dpi_scale;
    let band_limit = glow_spread + 1.5;

    let arc_frac = 0.24f32;
    let lead_soft = 0.022f32; // soft rounded comet nose
    let p = phase.rem_euclid(1.0);

    // Interior rectangle guaranteed to be strictly farther than `band_limit`
    // from the rounded border — skipped in O(1) per scanline.
    let inner_x0 = (x0 + band_limit + 2.0).ceil() as usize;
    let inner_x1 = (x1 - band_limit - 2.0).floor().max(0.0) as usize;
    let inner_y0 = (y0 + band_limit + 2.0).ceil() as usize;
    let inner_y1 = (y1 - band_limit - 2.0).floor().max(0.0) as usize;

    let br = f32::from(ACCENT_GREEN_IDLE.r);
    let bg = f32::from(ACCENT_GREEN_IDLE.g);
    let bb = f32::from(ACCENT_GREEN_IDLE.b);

    for y in 0..surface.height {
        let py = y as f32 + 0.5;
        let skip_row = y >= inner_y0 && y < inner_y1 && inner_x0 < inner_x1;
        let row_off = y * surface.width * 4;

        let mut x = 0usize;
        while x < surface.width {
            if skip_row && x == inner_x0 {
                x = inner_x1;
                continue;
            }

            let px = x as f32 + 0.5;
            let sd = sd_rounded_box(px - cx, py - cy, hx, hy, r);
            let abs_sd = sd.abs();

            if abs_sd < band_limit {
                // 1. Base ring + settling Selecting glow (fades smoothly into calm 38% ring)
                let base_cov = ((0.75 - (abs_sd - base_half_t)) / 1.5).clamp(0.0, 1.0);
                let mut out_a = base_cov * base_alpha;
                if base_glow_alpha > 0.002 && sd > 0.0 {
                    let g = (1.0 - sd / glow_spread).clamp(0.0, 1.0);
                    let ga = g * g * base_glow_alpha;
                    out_a = out_a + ga * (1.0 - out_a);
                }
                let mut out_r = br * out_a;
                let mut out_g = bg * out_a;
                let mut out_b = bb * out_a;

                // 2. Orbiting comet highlight + localized soft bloom
                if comet_weight > 0.002 {
                    let s = rounded_rect_perimeter_param(px, py, x0, y0, x1, y1, r);
                    let behind = (p - s).rem_euclid(1.0);
                    let ahead = (s - p).rem_euclid(1.0);

                    let comet_t = if behind < arc_frac {
                        Some(1.0 - behind / arc_frac)
                    } else if ahead < lead_soft {
                        let nose = 1.0 - ahead / lead_soft;
                        Some(nose * nose)
                    } else {
                        None
                    };

                    if let Some(u) = comet_t {
                        let intensity = u.powf(1.85) * comet_weight;

                        let radial = if sd >= 0.0 {
                            (1.0 - sd / glow_spread).clamp(0.0, 1.0)
                        } else {
                            (1.0 - (-sd) / (glow_spread * 0.45)).clamp(0.0, 1.0)
                        };
                        let glow_a = radial * radial * intensity * 0.42;
                        if glow_a > 0.001 {
                            let inv = 1.0 - glow_a;
                            out_r = br * glow_a + out_r * inv;
                            out_g = bg * glow_a + out_g * inv;
                            out_b = bb * glow_a + out_b * inv;
                            out_a = glow_a + out_a * inv;
                        }

                        let core_cov = ((0.75 - (abs_sd - comet_half_t)) / 1.5).clamp(0.0, 1.0);
                        let core_a = core_cov * intensity;
                        if core_a > 0.001 {
                            let tip = u * u * u;
                            let cr = (br + 105.0 * tip).min(255.0);
                            let cg = (bg + 52.0 * tip).min(255.0);
                            let cb = (bb + 88.0 * tip).min(255.0);
                            let inv = 1.0 - core_a;
                            out_r = cr * core_a + out_r * inv;
                            out_g = cg * core_a + out_g * inv;
                            out_b = cb * core_a + out_b * inv;
                            out_a = core_a + out_a * inv;
                        }
                    }
                }

                if out_a > 0.002 {
                    let idx = row_off + x * 4;
                    surface.bgra[idx] = out_b.round().clamp(0.0, 255.0) as u8;
                    surface.bgra[idx + 1] = out_g.round().clamp(0.0, 255.0) as u8;
                    surface.bgra[idx + 2] = out_r.round().clamp(0.0, 255.0) as u8;
                    surface.bgra[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }

            x += 1;
        }
    }
}

/// Renders the floating top-right Close badge during active casting with smooth
/// continuous hover (`0..1`) and press (`0..1`) transitions (flat Carbon + green
/// active ring -> flat crimson on hover, zero gradients).
pub fn render_stop_badge(size: usize, hover_t: f32, press_t: f32, dpi_scale: f32) -> Surface {
    let mut surface = Surface::new(size, size);
    let cx = size as f32 * 0.5;
    let cy = size as f32 * 0.5;
    let ht = hover_t.clamp(0.0, 1.0);
    let pt = press_t.clamp(0.0, 1.0);
    let base_r = (17.5 * dpi_scale).min(size as f32 * 0.36);
    let scale = lerp_f32(lerp_f32(1.0, 1.06, ht), 0.94, pt);
    let r = base_r * scale;

    surface.draw_soft_circle_shadow(cx, cy + 2.0 * dpi_scale, r, 6.5 * dpi_scale, 135);

    let hover_bg = lerp_rgba(CARBON_DISC_BG, Rgba::new(220, 42, 48, 250), ht);
    let bg = lerp_rgba(hover_bg, Rgba::new(185, 28, 36, 252), pt);
    let idle_rim = Rgba::new(
        ACCENT_GREEN_IDLE.r,
        ACCENT_GREEN_IDLE.g,
        ACCENT_GREEN_IDLE.b,
        235,
    );
    let rim_color = lerp_rgba(idle_rim, Rgba::new(255, 255, 255, 215), ht.max(pt));
    let rim_w = (lerp_f32(1.6, 1.4, ht.max(pt)) * dpi_scale).max(1.2);

    surface.fill_circle(cx, cy, r, bg);
    surface.stroke_circle(cx, cy, r - rim_w * 0.5, rim_w, rim_color);

    let arm = r * 0.34;
    let stroke = (2.0 * dpi_scale).max(1.75);
    let white = Rgba::new(255, 255, 255, 255);
    surface.draw_segment(cx - arm, cy - arm, cx + arm, cy + arm, stroke, white);
    surface.draw_segment(cx + arm, cy - arm, cx - arm, cy + arm, stroke, white);

    surface
}

/// Renders the D6 sleek 1.85:1 Fluent Glass Visor tray surface with 4x4
/// supersampling, translucent frosted lens fill, zero-seam adjacent two-tone
/// diagonal glare, and crisp rim (adapting automatically to Dark/Light taskbar
/// and lighting up green when VR glasses mode is active).
pub fn render_tray_icon_surface(size: usize, vr_active: bool, light_taskbar: bool) -> Surface {
    let mut surface = Surface::new(size, size);
    let visor = sample_sleek_visor_polygon(5.5, 25.5, 94.5, 74.5);

    let (rim_rgb, fill_a, bright_a, soft_a): ((u8, u8, u8), f32, f32, f32) =
        match (vr_active, light_taskbar) {
            (false, false) => (
                (245u8, 248u8, 252u8),
                44.0 / 255.0,
                125.0 / 255.0,
                58.0 / 255.0,
            ),
            (true, false) => (
                (
                    ACCENT_GREEN_IDLE.r,
                    ACCENT_GREEN_IDLE.g,
                    ACCENT_GREEN_IDLE.b,
                ),
                70.0 / 255.0,
                142.0 / 255.0,
                68.0 / 255.0,
            ),
            (false, true) => ((27u8, 32u8, 42u8), 32.0 / 255.0, 92.0 / 255.0, 44.0 / 255.0),
            (true, true) => (
                (20u8, 158u8, 80u8),
                54.0 / 255.0,
                112.0 / 255.0,
                52.0 / 255.0,
            ),
        };

    let stroke_half = if size <= 18 { 4.2 } else { 3.6 };
    let inv_size = 100.0 / size as f32;

    // Adjacent two-tone full-span diagonal glare geometry (0..100 grid):
    // left edge at bottom (y=82) shifts by +dx (+23) at top (y=18)
    let glare_x0 = 24.5f32;
    let glare_w_bright = 13.0f32;
    let glare_w_total = 23.0f32; // bright 13.0 + soft 10.0 touching seamlessly
    let glare_slope = 23.0f32 / 64.0f32;

    let extra_a = ((bright_a - soft_a) / (1.0 - soft_a)).max(0.0);

    for y in 0..size {
        for x in 0..size {
            let mut acc_a = 0.0f32;

            // 4x4 stratified supersampling per pixel for razor-sharp subpixel edges
            for sy in 0..4 {
                let ny = (y as f32 + (sy as f32 + 0.5) * 0.25) * inv_size;
                let band_shift = (50.0 - ny) * glare_slope;
                let left_edge = glare_x0 + band_shift;

                for sx in 0..4 {
                    let nx = (x as f32 + (sx as f32 + 0.5) * 0.25) * inv_size;
                    let d = sd_polygon(&visor, nx, ny);

                    let mut sample_a = 0.0f32;

                    if d < 0.0 {
                        sample_a = fill_a;
                        let dx = nx - left_edge;
                        if dx >= 0.0 && dx <= glare_w_total {
                            sample_a = 1.0 - (1.0 - sample_a) * (1.0 - soft_a);
                            if dx <= glare_w_bright {
                                sample_a = 1.0 - (1.0 - sample_a) * (1.0 - extra_a);
                            }
                        }
                    }

                    if d.abs() <= stroke_half {
                        sample_a = 1.0;
                    }

                    acc_a += sample_a;
                }
            }

            let alpha = (acc_a / 16.0).clamp(0.0, 1.0);
            if alpha > 0.001 {
                let a_u8 = (alpha * 255.0).round() as u8;
                let (pb, pg, pr, pa) = premul(Rgba::new(rim_rgb.0, rim_rgb.1, rim_rgb.2, a_u8));
                let idx = (y * size + x) * 4;
                surface.bgra[idx] = pb;
                surface.bgra[idx + 1] = pg;
                surface.bgra[idx + 2] = pr;
                surface.bgra[idx + 3] = pa;
            }
        }
    }

    surface
}

/// Creates a Win32 tray `HICON` from the D6 Fluent Glass Visor renderer.
pub fn create_tray_icon(size: usize, vr_active: bool, light_taskbar: bool) -> Result<HICON> {
    let surface = render_tray_icon_surface(size, vr_active, light_taskbar);
    surface_to_hicon(&surface)
}

fn surface_to_hicon(surface: &Surface) -> Result<HICON> {
    let w = surface.width as i32;
    let h = surface.height as i32;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // SAFETY: Creates a 32-bit RGBA DIB and empty monochrome mask for CreateIconIndirect.
    unsafe {
        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let color_bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .context("CreateDIBSection for tray icon")?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(color_bmp.0));
            anyhow::bail!("tray icon DIB returned null bits");
        }

        // Win32 CreateIconIndirect expects straight (unpremultiplied) BGRA in hbmColor,
        // whereas Surface stores premultiplied BGRA for UpdateLayeredWindow.
        let dst = std::slice::from_raw_parts_mut(bits.cast::<u8>(), surface.bgra.len());
        for (src_px, dst_px) in surface
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0)
        {
            let a = src_px[3];
            if a == 0 {
                dst_px.copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                dst_px.copy_from_slice(src_px);
            } else {
                let a32 = u32::from(a);
                dst_px[0] = ((u32::from(src_px[0]) * 255 + a32 / 2) / a32).min(255) as u8;
                dst_px[1] = ((u32::from(src_px[1]) * 255 + a32 / 2) / a32).min(255) as u8;
                dst_px[2] = ((u32::from(src_px[2]) * 255 + a32 / 2) / a32).min(255) as u8;
                dst_px[3] = a;
            }
        }

        // Zero-initialized 1-bpp AND mask required for 32-bit alpha icons.
        let mask_stride = (w as usize).div_ceil(16) * 2;
        let mask_zeros = vec![0u8; mask_stride * h as usize];
        let mask_bmp = CreateBitmap(w, h, 1, 1, Some(mask_zeros.as_ptr().cast()));
        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };

        let icon = CreateIconIndirect(&icon_info).context("CreateIconIndirect")?;
        let _ = DeleteObject(HGDIOBJ(color_bmp.0));
        let _ = DeleteObject(HGDIOBJ(mask_bmp.0));
        Ok(icon)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        capture::CapturedGray,
        qr::{detect_qr_codes, encode_qr},
    };

    #[test]
    fn rendered_surface_cast_qr_is_cleanly_decodable_at_2880x1920() {
        let payload = b"https://qr.alipay.com/fkx1234567890abcdef".to_vec();
        let matrix = encode_qr(&payload).expect("encode");
        // Original 200px QR on 96 DPI VR -> ~400px at 200% DPI on Surface Pro 11
        let (surface, _) = render_cast_surface(2880, 1920, &matrix, 400);

        let mut luma = Vec::with_capacity(surface.width * surface.height);
        for px in surface.bgra.as_chunks::<4>().0 {
            let b = u32::from(px[0]);
            let g = u32::from(px[1]);
            let r = u32::from(px[2]);
            luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
        }

        let captured = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: surface.width,
            height: surface.height,
            luma,
        };
        let detected = detect_qr_codes(&captured, true);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].payload, payload);
        // Verify QR stayed close to requested original size (~400px), not billboard-sized
        assert!(
            detected[0].rect.width() >= 340 && detected[0].rect.width() <= 460,
            "width={}",
            detected[0].rect.width()
        );
    }

    #[test]
    fn selecting_overlay_keeps_qr_center_clear_and_draws_top_right_button() {
        let monitor = ScreenRect {
            left: 0,
            top: 0,
            right: 960,
            bottom: 720,
        };
        let qr = ScreenRect {
            left: 300,
            top: 200,
            right: 540,
            bottom: 440,
        };
        let item = OverlayQrItem::from_screen_rect(qr, monitor, 1.0);
        let surface = render_selecting_overlay(960, 720, &[item], None, None, 1.0);

        // Backdrop outside QR is dimmed semi-transparent
        let bg_alpha = surface.bgra[(10 * 960 + 10) * 4 + 3];
        assert!((120..=150).contains(&bg_alpha), "bg_alpha={bg_alpha}");

        // Exact center of QR stays completely unobstructed (alpha=1 hit-test safe)
        // so embedded QR brand logos (WeChat/Alipay/Chrome) remain 100% visible
        let (cx, cy) = qr.center();
        let center_alpha = surface.bgra[(cy as usize * 960 + cx as usize) * 4 + 3];
        assert_eq!(center_alpha, 1);

        // Breathing gap between cutout edge (pad=6) and floating ring (pad=12)
        // remains dimmed backdrop rather than gluing the ring directly onto the cutout
        let gap_y = (qr.top - 9) as usize;
        let gap_idx = (gap_y * 960 + cx as usize) * 4;
        assert!(
            (120..=150).contains(&surface.bgra[gap_idx + 3]),
            "gap_alpha={}",
            surface.bgra[gap_idx + 3]
        );
        // Floating ring sits outward at pad=12 with visible green stroke
        let ring_y = (qr.top - 12) as usize;
        let ring_idx = (ring_y * 960 + cx as usize) * 4;
        assert!(
            surface.bgra[ring_idx + 1] > surface.bgra[ring_idx + 2] + 80,
            "ring_px={:?}",
            &surface.bgra[ring_idx..ring_idx + 4]
        );

        // Top-right circular button is opaque at the shared corner anchor
        let bx = item.button_center.0.round() as usize;
        let by = item.button_center.1.round() as usize;
        let btn_alpha = surface.bgra[(by * 960 + bx) * 4 + 3];
        assert!(btn_alpha >= 230, "btn_alpha={btn_alpha}");
    }

    #[test]
    fn tray_icon_renders_d6_visor_and_distinct_green_cast_state() {
        let idle = render_tray_icon_surface(24, false, false);
        let cast = render_tray_icon_surface(24, true, false);
        let light = render_tray_icon_surface(24, false, true);

        // Outer corner is transparent (frameless Windows 11 tray glyph)
        assert_eq!(idle.bgra[3], 0);
        // Visor top rim pixel is opaque white in dark mode, dark charcoal in light mode,
        // and green-dominant in cast mode
        let rim_idx = (6 * 24 + 12) * 4;
        assert!(idle.bgra[rim_idx + 3] > 200);
        assert!(idle.bgra[rim_idx + 2] > 200 && idle.bgra[rim_idx] > 200);
        assert!(light.bgra[rim_idx + 2] < 60 && light.bgra[rim_idx + 3] > 200);
        assert!(cast.bgra[rim_idx + 1] > cast.bgra[rim_idx + 2] + 100);
    }

    #[test]
    fn casting_border_frame_leaves_center_transparent_and_animates_comet() {
        let mut s0 = Surface::new(160, 160);
        let mut s1 = Surface::new(160, 160);
        render_casting_border_frame(&mut s0, 16.0, 0.12, 1.0, 1.0);
        render_casting_border_frame(&mut s1, 16.0, 0.62, 1.0, 1.0);

        // Interior QR region is strictly transparent (alpha == 0)
        assert_eq!(s0.bgra[(80 * 160 + 80) * 4 + 3], 0);
        // Border pixel on top edge is visible green
        let top_idx = (16 * 160 + 80) * 4;
        assert!(s0.bgra[top_idx + 3] > 60);
        assert!(s0.bgra[top_idx + 1] > s0.bgra[top_idx + 2]);
        // Advancing phase visibly moves the comet around the perimeter
        assert_ne!(s0.bgra, s1.bgra);
    }

    #[test]
    fn incremental_cast_card_update_matches_fresh_render_across_qr_versions() {
        let dense = encode_qr(&vec![b'A'; 420]).expect("encode dense");
        let small = encode_qr(b"https://example.com/hi").expect("encode small");

        let (mut incremental, mut dirty) = render_cast_surface(960, 640, &dense, 320);
        let (next_dirty, redraw) = paint_cast_qr_card(&mut incremental, &small, 320, Some(dirty));
        assert!(redraw.width() >= next_dirty.width() && redraw.height() >= next_dirty.height());
        dirty = next_dirty;

        let (fresh_small, _) = render_cast_surface(960, 640, &small, 320);
        assert_eq!(incremental.bgra, fresh_small.bgra);

        let (_, _) = paint_cast_qr_card(&mut incremental, &dense, 320, Some(dirty));
        let (fresh_dense, _) = render_cast_surface(960, 640, &dense, 320);
        assert_eq!(incremental.bgra, fresh_dense.bgra);
    }

    #[test]
    fn overlapping_selecting_items_keep_buttons_above_rings_and_match_full_redraw() {
        let monitor = ScreenRect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        // Item 1's left ring (left=288) cuts right across Item 0's top-right Cast button (~289, 170).
        // Item 2 overlaps Item 1 so transitive cluster closure covers all 3.
        let rects = [
            ScreenRect {
                left: 120,
                top: 180,
                right: 280,
                bottom: 340,
            },
            ScreenRect {
                left: 300,
                top: 140,
                right: 460,
                bottom: 300,
            },
            ScreenRect {
                left: 480,
                top: 160,
                right: 640,
                bottom: 320,
            },
        ];
        let dpi_scale = 1.0;
        let items: Vec<OverlayQrItem> = rects
            .iter()
            .map(|&r| OverlayQrItem::from_screen_rect(r, monitor, dpi_scale))
            .collect();
        let dirty_bounds: Vec<ScreenRect> = items
            .iter()
            .map(|it| selecting_item_dirty_bounds(it, 800, 600, dpi_scale))
            .collect();

        // 1. Z-order: Item 1's ring must NOT paint bright green over Item 0's Cast button disc.
        let idle = render_selecting_overlay(800, 600, &items, None, None, dpi_scale);
        let probe_x = (items[0].button_center.0 - 1.0).round() as usize;
        let probe_y = (items[0].button_center.1 - 10.0).round() as usize;
        let px = &idle.bgra[(probe_y * 800 + probe_x) * 4..(probe_y * 800 + probe_x) * 4 + 4];
        assert!(
            px[1] < 80,
            "neighbor green ring leaked over Cast button disc: bgra={px:?}"
        );

        // 2. Hit-test priority: clicking Item 0's visible Cast button wins over Item 1's frame.
        let bx = items[0].button_center.0.round() as i32;
        let by = items[0].button_center.1.round() as i32;
        assert_eq!(hit_test_selecting_items(&items, bx, by, None), Some(0));

        // 3. Incremental hover redraw on Item 0 matches full fresh render bit-for-bit
        // (proving zero neighbor truncation and zero double-blending).
        let backdrop = build_selecting_backdrop(800, 600, &items, dpi_scale);
        let mut incremental = Surface {
            width: 800,
            height: 600,
            bgra: idle.bgra.clone(),
        };
        let mut anims = vec![QrItemAnim::default(); items.len()];
        anims[0].hover_t = 1.0;

        let cluster = expand_dirty_cluster(&dirty_bounds, &[0]);
        assert_eq!(cluster, vec![0, 1, 2]);
        for &idx in &cluster {
            copy_surface_rect(&mut incremental, &backdrop, dirty_bounds[idx]);
        }
        draw_selecting_items_layered(
            &mut incremental,
            &items,
            &anims,
            &cluster,
            Some(0),
            dpi_scale,
        );

        let fresh = render_selecting_overlay(800, 600, &items, Some(0), None, dpi_scale);
        assert_eq!(incremental.bgra, fresh.bgra);
    }
}

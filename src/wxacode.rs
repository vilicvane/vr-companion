//! Pure-Rust geometric detector for WeChat Mini Program codes ("葵花码" / WxACode).
//!
//! Instead of decoding proprietary payloads (unnecessary for pixel-crop casting),
//! locates circular WxACode symbols directly via:
//! 1. Local 16x16 contrast-propagating adaptive binarization (handles black,
//!    colored brand themes like WeChat green, and dark-mode inverted codes).
//! 2. Horizontal + vertical 5-run concentric bullseye detection (`outer:gap:dot:gap:outer`)
//!    followed by 16-angle circularity verification (rejects square QR finders).
//! 3. 90° isosceles right-triangle trio matching (top-left, top-right, bottom-left
//!    bullseyes) with exact scale ratio & 4th-corner exclusion.
//! 4. Annular sunburst ring frequency verification across the 72-ray code band
//!    to eliminate accidental circular UI false positives.

use crate::{capture::CapturedGray, display::ScreenRect};

#[derive(Debug, Clone, PartialEq)]
pub struct DetectedWxACode {
    pub rect: ScreenRect,
    pub center: (f32, f32),
    pub outer_radius: f32,
    pub score: f32,
}

#[derive(Debug, Clone, Copy)]
struct Bullseye {
    cx: f32,
    cy: f32,
    radius: f32,
    fg_dark: bool,
    score: f32,
}

/// Binary grid where `1` = darker than local adaptive threshold, `0` = lighter.
struct BinaryMap {
    w: usize,
    h: usize,
    bits: Vec<u8>,
}

impl BinaryMap {
    fn from_gray(img: &CapturedGray) -> Self {
        let w = img.width;
        let h = img.height;
        const BLK: usize = 16;
        let bw = w.div_ceil(BLK);
        let bh = h.div_ceil(BLK);

        let mut raw_thr = vec![0u16; bw * bh];
        let mut has_contrast = vec![false; bw * bh];

        for by in 0..bh {
            let y0 = by * BLK;
            let y1 = (y0 + BLK).min(h);
            for bx in 0..bw {
                let x0 = bx * BLK;
                let x1 = (x0 + BLK).min(w);
                let mut lo = 255u8;
                let mut hi = 0u8;
                for y in y0..y1 {
                    let row = &img.luma[y * w + x0..y * w + x1];
                    for &v in row {
                        if v < lo {
                            lo = v;
                        }
                        if v > hi {
                            hi = v;
                        }
                    }
                }
                let bi = by * bw + bx;
                if hi.saturating_sub(lo) >= 24 {
                    raw_thr[bi] = (u16::from(lo) + u16::from(hi)) / 2;
                    has_contrast[bi] = true;
                } else {
                    raw_thr[bi] = u16::from(lo);
                }
            }
        }

        // Propagate thresholds from contrasting edge blocks across 3x3 block
        // neighborhoods (heavily weighting the block's own threshold when it has
        // contrast) so dark desktop borders outside a white card never drag down
        // the threshold of colored/thin WxACode strokes inside the card.
        let mut thr = vec![128u8; bw * bh];
        for by in 0..bh {
            let ny0 = by.saturating_sub(1);
            let ny1 = (by + 1).min(bh - 1);
            for bx in 0..bw {
                let bi = by * bw + bx;
                let nx0 = bx.saturating_sub(1);
                let nx1 = (bx + 1).min(bw - 1);
                let mut sum = 0u32;
                let mut weight = 0u32;
                for ny in ny0..=ny1 {
                    for nx in nx0..=nx1 {
                        let ni = ny * bw + nx;
                        if has_contrast[ni] {
                            let w_blk = if ni == bi { 4 } else { 1 };
                            sum += u32::from(raw_thr[ni]) * w_blk;
                            weight += w_blk;
                        }
                    }
                }
                thr[bi] = sum.checked_div(weight).map_or(128, |v| v as u8);
            }
        }

        let mut bits = vec![0u8; w * h];
        for y in 0..h {
            let by = y / BLK;
            let row_off = y * w;
            let thr_row = &thr[by * bw..(by + 1) * bw];
            for (bx, &t) in thr_row.iter().enumerate() {
                let x0 = bx * BLK;
                let x1 = (x0 + BLK).min(w);
                for x in x0..x1 {
                    if img.luma[row_off + x] < t {
                        bits[row_off + x] = 1;
                    }
                }
            }
        }

        Self { w, h, bits }
    }

    #[inline]
    fn is_fg(&self, x: i32, y: i32, fg_dark: bool) -> bool {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return false;
        }
        let dark = self.bits[y as usize * self.w + x as usize] != 0;
        if fg_dark { dark } else { !dark }
    }
}

/// Checks if a 5-run `[outer_fg, gap_bg, center_fg, gap_bg, outer_fg]` matches
/// the official WeChat WxACode concentric bullseye proportions (~15%:25.5%:19%:25.5%:15%).
#[inline]
fn matches_bullseye_runs(r: [u32; 5]) -> bool {
    let total = r[0] + r[1] + r[2] + r[3] + r[4];
    if !(8..=180).contains(&total) {
        return false;
    }
    if r[0] == 0 || r[4] == 0 || r[1] == 0 || r[3] == 0 || r[2] == 0 || r[1] + r[3] < 3 {
        return false;
    }
    // Symmetric outer ring & white gap widths (with small-pixel rounding slack).
    if r[0] > r[4] * 2 + 2 || r[4] > r[0] * 2 + 2 {
        return false;
    }
    if r[1] > r[3] * 2 + 2 || r[3] > r[1] * 2 + 2 {
        return false;
    }

    let outer_pct = (r[0] + r[4]) * 100 / total;
    let gap_pct = (r[1] + r[3]) * 100 / total;
    let dot_pct = r[2] * 100 / total;

    // Distinct from standard QR square finders (1:1:3:1:1 => gap 28%, dot 43%):
    // WxACode bullseyes have wide white gaps (~51%) and a smaller center dot (~19%).
    (14..=52).contains(&outer_pct)
        && (32..=68).contains(&gap_pct)
        && (9..=36).contains(&dot_pct)
        && (r[1] + r[3]) > r[2]
}

/// Measures a 5-run along a vertical column passing through `(x, y)` inside the
/// center dot, returning `(cy, total_diameter)`.
fn verify_vertical_5run(map: &BinaryMap, x: i32, y: i32, fg_dark: bool) -> Option<(f32, f32)> {
    if !map.is_fg(x, y, fg_dark) {
        return None;
    }

    let h = map.h as i32;
    let max_span = 180i32;

    let mut top = y;
    while top > 0 && y - top < 65 && map.is_fg(x, top - 1, fg_dark) {
        top -= 1;
    }
    let mut bot = y;
    while bot + 1 < h && bot - top < 65 && map.is_fg(x, bot + 1, fg_dark) {
        bot += 1;
    }
    let r2 = (bot - top + 1) as u32;
    if r2 > 64 {
        return None;
    }

    let min_u = (top - max_span).max(0);
    let mut u1 = top - 1;
    while u1 >= min_u && !map.is_fg(x, u1, fg_dark) {
        u1 -= 1;
    }
    let r1 = (top - 1 - u1) as u32;

    let mut u0 = u1;
    while u0 >= min_u && map.is_fg(x, u0, fg_dark) {
        u0 -= 1;
    }
    let r0 = (u1 - u0) as u32;

    let max_d = (bot + max_span).min(h - 1);
    let mut d1 = bot + 1;
    while d1 <= max_d && !map.is_fg(x, d1, fg_dark) {
        d1 += 1;
    }
    let r3 = (d1 - (bot + 1)) as u32;

    let mut d0 = d1;
    while d0 <= max_d && map.is_fg(x, d0, fg_dark) {
        d0 += 1;
    }
    let r4 = (d0 - d1) as u32;

    let runs = [r0, r1, r2, r3, r4];
    if !matches_bullseye_runs(runs) {
        return None;
    }
    let start_y = (u0 + 1) as f32;
    let end_y = d0 as f32;
    Some(((start_y + end_y - 1.0) * 0.5, end_y - start_y))
}

/// Refines a horizontal 5-run at `(x, y)` inside the center dot, returning `(cx, total_diameter)`.
fn verify_horizontal_5run(map: &BinaryMap, x: i32, y: i32, fg_dark: bool) -> Option<(f32, f32)> {
    if !map.is_fg(x, y, fg_dark) {
        return None;
    }

    let w = map.w as i32;
    let max_span = 180i32;

    let mut left = x;
    while left > 0 && x - left < 65 && map.is_fg(left - 1, y, fg_dark) {
        left -= 1;
    }
    let mut right = x;
    while right + 1 < w && right - left < 65 && map.is_fg(right + 1, y, fg_dark) {
        right += 1;
    }
    let r2 = (right - left + 1) as u32;
    if r2 > 64 {
        return None;
    }

    let min_l = (left - max_span).max(0);
    let mut l1 = left - 1;
    while l1 >= min_l && !map.is_fg(l1, y, fg_dark) {
        l1 -= 1;
    }
    let r1 = (left - 1 - l1) as u32;

    let mut l0 = l1;
    while l0 >= min_l && map.is_fg(l0, y, fg_dark) {
        l0 -= 1;
    }
    let r0 = (l1 - l0) as u32;

    let max_r = (right + max_span).min(w - 1);
    let mut rr1 = right + 1;
    while rr1 <= max_r && !map.is_fg(rr1, y, fg_dark) {
        rr1 += 1;
    }
    let r3 = (rr1 - (right + 1)) as u32;

    let mut rr0 = rr1;
    while rr0 <= max_r && map.is_fg(rr0, y, fg_dark) {
        rr0 += 1;
    }
    let r4 = (rr0 - rr1) as u32;

    let runs = [r0, r1, r2, r3, r4];
    if !matches_bullseye_runs(runs) {
        return None;
    }
    let start_x = (l0 + 1) as f32;
    let end_x = rr0 as f32;
    Some(((start_x + end_x - 1.0) * 0.5, end_x - start_x))
}

/// Verifies 360° circular symmetry of a candidate bullseye across 16 angles
/// (crucially separating circular WxACode bullseyes from square QR finders on
/// the 45° diagonals). Returns a quality score in `0..=3.0` on success.
fn verify_radial_bullseye(
    map: &BinaryMap,
    cx: f32,
    cy: f32,
    radius: f32,
    fg_dark: bool,
) -> Option<f32> {
    if radius < 4.0 {
        return None;
    }

    // 1. Center dot (origin + 4 close offsets)
    let mut dot_hits = 0u32;
    let dot_off = (radius * 0.10).min(2.0);
    let dot_pts = [
        (cx, cy),
        (cx + dot_off, cy),
        (cx - dot_off, cy),
        (cx, cy + dot_off),
        (cx, cy - dot_off),
    ];
    for (px, py) in dot_pts {
        if map.is_fg(px.round() as i32, py.round() as i32, fg_dark) {
            dot_hits += 1;
        }
    }
    let dot_frac = dot_hits as f32 / 5.0;
    if dot_frac < 0.80 {
        return None;
    }

    // 2. Concentric rings at 16 angles (22.5° steps, hitting exact 0°/45°/90°/...)
    let mut gap_hits = 0u32;
    let mut ring_hits = 0u32;
    let mut outer_bg_hits = 0u32;
    let mut diag_outer_bg = 0u32;

    for i in 0..16u32 {
        let a = (i as f32) * (std::f32::consts::TAU / 16.0);
        let (sa, ca) = a.sin_cos();

        // White gap ring at ~0.46 * radius
        let gx = (cx + ca * radius * 0.46).round() as i32;
        let gy = (cy + sa * radius * 0.46).round() as i32;
        if !map.is_fg(gx, gy, fg_dark) {
            gap_hits += 1;
        }

        // Outer dark ring at ~0.85 * radius (allow 1px radial slack for small sizes)
        let rx0 = (cx + ca * radius * 0.85).round() as i32;
        let ry0 = (cy + sa * radius * 0.85).round() as i32;
        let ring_ok = map.is_fg(rx0, ry0, fg_dark)
            || (radius < 14.0
                && (map.is_fg(
                    (cx + ca * radius * 0.78).round() as i32,
                    (cy + sa * radius * 0.78).round() as i32,
                    fg_dark,
                ) || map.is_fg(
                    (cx + ca * radius * 0.92).round() as i32,
                    (cy + sa * radius * 0.92).round() as i32,
                    fg_dark,
                )));
        if ring_ok {
            ring_hits += 1;
        }

        // Clear outer halo at ~1.22 * radius
        let ox = (cx + ca * radius * 1.22).round() as i32;
        let oy = (cy + sa * radius * 1.22).round() as i32;
        if !map.is_fg(ox, oy, fg_dark) {
            outer_bg_hits += 1;
            if i % 4 == 2 {
                // Exact 45°, 135°, 225°, 315° diagonals
                diag_outer_bg += 1;
            }
        }
    }

    let gap_frac = gap_hits as f32 / 16.0;
    let ring_frac = ring_hits as f32 / 16.0;
    let outer_frac = outer_bg_hits as f32 / 16.0;

    // A square QR finder has its corners out at 1.414*r along 45° diagonals,
    // so diag_outer_bg is 0 for squares and 3..4 for circular bullseyes.
    let min_ring = if radius < 7.5 { 0.75 } else { 0.81 };
    if gap_frac < min_ring || ring_frac < min_ring || outer_frac < 0.56 || diag_outer_bg < 3 {
        return None;
    }

    Some(dot_frac + gap_frac + ring_frac)
}

fn find_bullseyes(map: &BinaryMap, row_step: usize) -> Vec<Bullseye> {
    let mut raw: Vec<Bullseye> = Vec::new();
    let w = map.w;
    let h = map.h;

    for y in (4..h.saturating_sub(4)).step_by(row_step.max(1)) {
        let row = &map.bits[y * w..(y + 1) * w];
        let mut runs = [0u32; 5];
        let mut run_count = 0usize;
        let mut cur_val = row[0];
        let mut cur_len = 1u32;

        for x in 1..=w {
            let next_val = row.get(x).copied();
            if next_val == Some(cur_val) {
                cur_len += 1;
                continue;
            }

            // Shift completed run into the 5-run window.
            if run_count < 5 {
                runs[run_count] = cur_len;
                run_count += 1;
            } else {
                runs.copy_within(1..5, 0);
                runs[4] = cur_len;
            }

            if run_count == 5 && matches_bullseye_runs(runs) {
                let total = runs[0] + runs[1] + runs[2] + runs[3] + runs[4];
                let fg_dark = cur_val != 0;
                let end_x = x as i32;
                let cx0 = end_x - (total as i32) / 2;

                if let Some((cy, v_diam)) = verify_vertical_5run(map, cx0, y as i32, fg_dark) {
                    let ratio = (total as f32) / v_diam.max(1.0);
                    if (0.78..=1.28).contains(&ratio)
                        && let Some((cx, h_diam)) =
                            verify_horizontal_5run(map, cx0, cy.round() as i32, fg_dark)
                    {
                        let aspect = h_diam / v_diam.max(1.0);
                        if (0.80..=1.25).contains(&aspect) {
                            let radius = (h_diam + v_diam) * 0.25;
                            if let Some(score) =
                                verify_radial_bullseye(map, cx, cy, radius, fg_dark)
                            {
                                raw.push(Bullseye {
                                    cx,
                                    cy,
                                    radius,
                                    fg_dark,
                                    score,
                                });
                            }
                        }
                    }
                }
            }

            if let Some(v) = next_val {
                cur_val = v;
                cur_len = 1;
            }
        }
    }

    // Cluster duplicate hits from neighboring scanlines and keep the strongest
    // candidate per physical bullseye.
    raw.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut clustered: Vec<Bullseye> = Vec::new();
    for cand in raw {
        let dup = clustered.iter().any(|existing| {
            existing.fg_dark == cand.fg_dark
                && (existing.cx - cand.cx).hypot(existing.cy - cand.cy)
                    <= existing.radius.max(cand.radius) * 0.75
        });
        if !dup {
            clustered.push(cand);
            if clustered.len() >= 64 {
                break;
            }
        }
    }

    clustered
}

/// Verifies the radial sunburst module band between the center logo and the
/// outer edge of a candidate WxACode, rejecting accidental circular icons.
fn verify_sunburst_annulus(
    map: &BinaryMap,
    center: (f32, f32),
    r_finder: f32,
    eyes: [(f32, f32); 3],
    fourth_corner: (f32, f32),
    avg_eye_r: f32,
    fg_dark: bool,
) -> Option<f32> {
    let (cx, cy) = center;
    let ring_fracs = [0.48f32, 0.58, 0.68, 0.78];
    let eye_excl_sq = (avg_eye_r * 1.55).powi(2);
    let badge_excl_sq = (r_finder * 0.38).powi(2);

    let mut total_samples = 0u32;
    let mut fg_samples = 0u32;
    let mut total_transitions = 0u32;

    for &rf in &ring_fracs {
        let r = r_finder * rf;
        let mut prev: Option<bool> = None;
        // Sample at 2° intervals (180 samples = 2.5x Nyquist over the 72 radial
        // slots) so we never phase-lock onto the narrow gaps between sunburst rays.
        for step in 0..180u32 {
            let a = (step as f32) * (std::f32::consts::TAU / 180.0);
            let (sa, ca) = a.sin_cos();
            let px = cx + ca * r;
            let py = cy + sa * r;

            // Skip regions occupied by the 3 bullseyes or the bottom-right Mini Program icon.
            let near_eye = eyes
                .iter()
                .any(|&(ex, ey)| (px - ex).powi(2) + (py - ey).powi(2) <= eye_excl_sq);
            let near_badge =
                (px - fourth_corner.0).powi(2) + (py - fourth_corner.1).powi(2) <= badge_excl_sq;
            if near_eye || near_badge {
                prev = None;
                continue;
            }

            let ix = px.round() as i32;
            let iy = py.round() as i32;
            if ix < 0 || iy < 0 || ix >= map.w as i32 || iy >= map.h as i32 {
                prev = None;
                continue;
            }

            let cur = map.is_fg(ix, iy, fg_dark);
            total_samples += 1;
            if cur {
                fg_samples += 1;
            }
            if let Some(p) = prev
                && p != cur
            {
                total_transitions += 1;
            }
            prev = Some(cur);
        }
    }

    if total_samples < 260 {
        return None;
    }

    let fg_ratio = fg_samples as f32 / total_samples as f32;
    let avg_transitions_per_ring = total_transitions as f32 / ring_fracs.len() as f32;

    // Official WxACode inner sunburst bands sit around 15-65% FG with ~20-70 transitions/ring.
    if !(0.10..=0.72).contains(&fg_ratio) || avg_transitions_per_ring < 12.0 {
        return None;
    }

    Some(avg_transitions_per_ring)
}

/// Detects all WeChat Mini Program codes ("葵花码" / WxACode) in `image`.
pub fn detect_wxacodes(image: &CapturedGray, full_screen: bool) -> Vec<DetectedWxACode> {
    if image.width < 64 || image.height < 64 {
        return Vec::new();
    }

    let map = BinaryMap::from_gray(image);
    let row_step = if full_screen && image.width >= 1000 {
        2
    } else {
        1
    };
    let eyes = find_bullseyes(&map, row_step);
    if eyes.len() < 3 {
        return Vec::new();
    }

    let mut found: Vec<DetectedWxACode> = Vec::new();
    let dist = |a: &Bullseye, b: &Bullseye| (a.cx - b.cx).hypot(a.cy - b.cy);

    for i in 0..eyes.len() {
        for j in (i + 1)..eyes.len() {
            if eyes[i].fg_dark != eyes[j].fg_dark {
                continue;
            }
            for k in (j + 1)..eyes.len() {
                if eyes[i].fg_dark != eyes[k].fg_dark {
                    continue;
                }

                let a = &eyes[i];
                let b = &eyes[j];
                let c = &eyes[k];

                let min_r = a.radius.min(b.radius).min(c.radius);
                let max_r = a.radius.max(b.radius).max(c.radius);
                if max_r > min_r * 1.38 {
                    continue;
                }

                let mut edges = [(i, j, dist(a, b)), (i, k, dist(a, c)), (j, k, dist(b, c))];
                edges.sort_by(|x, y| x.2.total_cmp(&y.2));
                let leg0 = edges[0].2;
                let leg1 = edges[1].2;
                let hyp = edges[2].2;
                let leg = (leg0 + leg1) * 0.5;

                if leg0 < 40.0 {
                    continue;
                }
                if (leg1 - leg0) / leg > 0.13 {
                    continue;
                }
                if (hyp / leg - std::f32::consts::SQRT_2).abs() > 0.15 {
                    continue;
                }

                let avg_r = (a.radius + b.radius + c.radius) / 3.0;
                let leg_to_eye = leg / avg_r.max(1.0);
                // Real official WxACode measured ratio is ~12.54.
                if !(8.0..=18.5).contains(&leg_to_eye) {
                    continue;
                }

                // Hypotenuse connects the two acute vertices; opposite vertex is the right angle.
                let (h0, h1) = (edges[2].0, edges[2].1);
                let right_idx = i + j + k - h0 - h1;
                let p_right = &eyes[right_idx];
                let p_h0 = &eyes[h0];
                let p_h1 = &eyes[h1];

                let cx = (p_h0.cx + p_h1.cx) * 0.5;
                let cy = (p_h0.cy + p_h1.cy) * 0.5;
                let r_finder = hyp * 0.5;
                let fourth = (
                    p_h0.cx + p_h1.cx - p_right.cx,
                    p_h0.cy + p_h1.cy - p_right.cy,
                );

                // Reject 4-corner grids (a WxACode has 3 bullseyes, not 4).
                let has_fourth_eye = eyes.iter().enumerate().any(|(idx, e)| {
                    idx != i
                        && idx != j
                        && idx != k
                        && e.fg_dark == a.fg_dark
                        && (e.cx - fourth.0).hypot(e.cy - fourth.1) <= avg_r * 1.5
                });
                if has_fourth_eye {
                    continue;
                }

                let Some(tx_score) = verify_sunburst_annulus(
                    &map,
                    (cx, cy),
                    r_finder,
                    [(a.cx, a.cy), (b.cx, b.cy), (c.cx, c.cy)],
                    fourth,
                    avg_r,
                    a.fg_dark,
                ) else {
                    continue;
                };

                let outer_radius = r_finder * 1.18;
                let half = outer_radius.round() as i32;
                let left = ((cx.round() as i32) - half).max(0);
                let top = ((cy.round() as i32) - half).max(0);
                let right = ((cx.round() as i32) + half).min(image.width as i32);
                let bottom = ((cy.round() as i32) + half).min(image.height as i32);
                if right - left < 56 || bottom - top < 56 {
                    continue;
                }

                let rect = ScreenRect {
                    left: image.origin_x + left,
                    top: image.origin_y + top,
                    right: image.origin_x + right,
                    bottom: image.origin_y + bottom,
                };
                let score = a.score + b.score + c.score + tx_score * 0.05;
                found.push(DetectedWxACode {
                    rect,
                    center: (image.origin_x as f32 + cx, image.origin_y as f32 + cy),
                    outer_radius,
                    score,
                });
            }
        }
    }

    // Deduplicate overlapping detections keeping the highest score.
    found.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut deduped: Vec<DetectedWxACode> = Vec::new();
    for cand in found {
        let dup = deduped.iter().any(|existing| {
            existing.rect.iou(cand.rect) > 0.25
                || existing
                    .rect
                    .contains(cand.center.0.round() as i32, cand.center.1.round() as i32)
        });
        if !dup {
            deduped.push(cand);
        }
    }

    deduped.sort_by_key(|c| (c.rect.left, c.rect.top));
    deduped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::qr::encode_qr;

    /// Synthesizes a realistic WxACode (matching measured official geometry:
    /// 3 circular bullseyes at 90° isosceles corners + 72-ray sunburst + center disc).
    fn paint_synthetic_wxacode(
        canvas: &mut [u8],
        cw: usize,
        ch: usize,
        center: (f32, f32),
        size: f32,
        fg: u8,
        bg: u8,
    ) {
        let (cx, cy) = center;
        let scale = size / 500.0;
        let r_finder = 208.3 * scale;
        let r_eye = 23.5 * scale;
        let leg_half = r_finder * std::f32::consts::FRAC_1_SQRT_2;

        let half = (size * 0.54).ceil() as i32;
        let x0 = (cx as i32 - half).max(0) as usize;
        let x1 = (cx as i32 + half).min(cw as i32) as usize;
        let y0 = (cy as i32 - half).max(0) as usize;
        let y1 = (cy as i32 + half).min(ch as i32) as usize;

        for y in y0..y1 {
            for x in x0..x1 {
                canvas[y * cw + x] = bg;
            }
        }

        let eyes = [
            (cx - leg_half, cy - leg_half),
            (cx + leg_half, cy - leg_half),
            (cx - leg_half, cy + leg_half),
        ];
        let badge = (cx + leg_half, cy + leg_half);

        // Paint 72 radial sunburst rays between 0.45*r_finder and 1.15*r_finder
        for y in y0..y1 {
            for x in x0..x1 {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let r = dx.hypot(dy);
                if r < r_finder * 0.44 || r > r_finder * 1.15 {
                    continue;
                }
                let near_eye = eyes
                    .iter()
                    .any(|&(ex, ey)| (x as f32 - ex).hypot(y as f32 - ey) < r_eye * 1.35);
                let near_badge = (x as f32 - badge.0).hypot(y as f32 - badge.1) < r_finder * 0.34;
                if near_eye || near_badge {
                    continue;
                }
                let angle = dy.atan2(dx).rem_euclid(std::f32::consts::TAU);
                let slot = ((angle / std::f32::consts::TAU) * 72.0) as usize;
                let ring = (((r - r_finder * 0.44) / (r_finder * 0.71)) * 16.0) as usize;
                let slot_frac = ((angle / std::f32::consts::TAU) * 72.0).fract();
                if (0.20..=0.80).contains(&slot_frac) && ((slot * 17 + ring * 31) % 7) < 3 {
                    canvas[y * cw + x] = fg;
                }
            }
        }

        // Paint the 3 official-ratio circular bullseyes (dot<=0.19r, gap 0.19..0.70r, ring 0.70..1.0r)
        for (ex, ey) in eyes {
            let er = r_eye.ceil() as i32 + 1;
            for py in (ey as i32 - er).max(0)..=(ey as i32 + er).min(ch as i32 - 1) {
                for px in (ex as i32 - er).max(0)..=(ex as i32 + er).min(cw as i32 - 1) {
                    let d = (px as f32 - ex).hypot(py as f32 - ey) / r_eye;
                    if d <= 0.20 || (0.70..=1.00).contains(&d) {
                        canvas[py as usize * cw + px as usize] = fg;
                    }
                }
            }
        }
    }

    #[test]
    fn detects_standard_colored_and_dark_mode_wxacodes_without_qr_false_positives() {
        let w = 1600;
        let h = 900;
        // Dark-theme desktop background
        let mut luma = vec![28u8; w * h];

        // 1. Standard black-on-white WxACode (260px)
        paint_synthetic_wxacode(&mut luma, w, h, (300.0, 260.0), 260.0, 12, 250);
        // 2. WeChat-green-on-white colored WxACode (170px, green luma ~126)
        paint_synthetic_wxacode(&mut luma, w, h, (820.0, 560.0), 170.0, 126, 252);
        // 3. Inverted white-on-dark WxACode (210px)
        paint_synthetic_wxacode(&mut luma, w, h, (1300.0, 300.0), 210.0, 240, 20);

        // 4. Standard square QR code on the same desktop must NOT be misdetected as WxACode
        let qr = encode_qr(b"https://example.com/square-qr-control").expect("encode qr");
        let qx0 = 600usize;
        let qy0 = 120usize;
        let mpx = 7usize;
        let quiet = 4usize;
        let total = (qr.modules_per_side + quiet * 2) * mpx;
        for y in 0..total {
            for x in 0..total {
                luma[(qy0 + y) * w + (qx0 + x)] = 250;
            }
        }
        for my in 0..qr.modules_per_side {
            for mx in 0..qr.modules_per_side {
                if qr.is_dark(mx, my) {
                    for dy in 0..mpx {
                        for dx in 0..mpx {
                            luma[(qy0 + (my + quiet) * mpx + dy) * w
                                + (qx0 + (mx + quiet) * mpx + dx)] = 10;
                        }
                    }
                }
            }
        }

        let img = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            luma,
        };
        let detected = detect_wxacodes(&img, true);
        assert_eq!(detected.len(), 3, "detected={detected:?}");
        assert!((detected[0].center.0 - 300.0).abs() < 8.0);
        assert!((detected[1].center.0 - 820.0).abs() < 8.0);
        assert!((detected[2].center.0 - 1300.0).abs() < 8.0);
    }
}

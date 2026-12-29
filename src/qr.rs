use crate::{capture::CapturedGray, display::ScreenRect};
use anyhow::{Result, anyhow};
use qrcode::{Color, EcLevel, QrCode, Version, bits::Bits};
use rxing::{
    Binarizer, BinaryBitmap, DecodeHints, Luma8LuminanceSource, Point,
    common::{BitMatrix, DetectorRXingResult, GlobalHistogramBinarizer, HybridBinarizer},
    multi::qrcode::detector::MultiFinderPatternFinder,
    qrcode::{
        decoder::{self, QRCodeDecoderMetaData},
        detector::{Detector, FinderPatternInfo, QRCodeDetectorResult},
    },
};
use std::time::{Duration, Instant};

/// Upper bounds on candidate triangle verification per binarizer pass so even
/// pathological repetitive grids (e.g. walls of dozens of identical QRs) stay
/// bounded to milliseconds instead of exploding combinatorially.
const MAX_RXING_DECODE_ATTEMPTS: usize = 512;
const RXING_PASS_TIME_BUDGET: Duration = Duration::from_millis(600);
/// Maximum ROI pixel area allowed to invoke single-QR `Detector::detect_with_hints`
/// fallback (which tolerates >10% perspective skew on a single code).
const MAX_SINGLE_DETECTOR_FALLBACK_PIXELS: usize = 640 * 640;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedQr {
    pub rect: ScreenRect,
    pub corners: [(i32, i32); 4],
    pub payload: Vec<u8>,
    /// Canonical frame identity key distinguishing updates across both normal
    /// payloads and Structured Append chunks.
    pub frame_key: Vec<u8>,
    /// Preserved raw module grid when `encode_qr` cannot represent the source
    /// faithfully (e.g. Structured Append headers or max-capacity Version 40-L).
    pub direct_matrix: Option<QrMatrix>,
}

impl DetectedQr {
    /// Builds the clean display matrix for `CastWindow`, forwarding `direct_matrix`
    /// verbatim for Structured Append / overflow QRs and re-encoding crisp modules
    /// (stripping center logos/noise) for regular QRs.
    pub fn to_cast_matrix(&self) -> Result<QrMatrix> {
        if let Some(matrix) = &self.direct_matrix {
            return Ok(matrix.clone());
        }
        encode_qr(&self.payload)
    }
}

/// Remembers which binarizer & polarity succeeded on the previous frame so
/// high-frequency animated QR tracking hits the fastest pass immediately.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrackHint {
    pub prefer_global: bool,
    pub prefer_inverted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QrMatrix {
    pub modules_per_side: usize,
    pub dark: Vec<bool>,
}

impl QrMatrix {
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.modules_per_side + x]
    }
}

pub fn encode_qr(payload: &[u8]) -> Result<QrMatrix> {
    let code = encode_qr_with_ec(payload, EcLevel::M)
        .or_else(|_| encode_qr_with_ec(payload, EcLevel::L))?;

    let side = code.width();
    let dark = code
        .into_colors()
        .into_iter()
        .map(|c| c == Color::Dark)
        .collect();

    Ok(QrMatrix {
        modules_per_side: side,
        dark,
    })
}

fn encode_qr_with_ec(payload: &[u8], ec_level: EcLevel) -> Result<QrCode> {
    if payload.is_ascii() {
        return QrCode::with_error_correction_level(payload, ec_level)
            .map_err(|e| anyhow!("encode ASCII QR payload: {e:?}"));
    }

    // For non-ASCII payloads, avoid qrcode's automatic Kanji optimizer (which
    // can misclassify UTF-8 Chinese byte pairs as Shift-JIS Kanji segments) and
    // emit explicit Byte mode with UTF-8 ECI (26) when valid UTF-8.
    let is_utf8 = std::str::from_utf8(payload).is_ok();
    for v in 1..=40 {
        let mut bits = Bits::new(Version::Normal(v));
        let ok = (!is_utf8 || bits.push_eci_designator(26).is_ok())
            && bits.push_byte_data(payload).is_ok()
            && bits.push_terminator(ec_level).is_ok();
        if ok && let Ok(code) = QrCode::with_bits(bits, ec_level) {
            return Ok(code);
        }
    }

    Err(anyhow!(
        "QR payload too large ({} bytes) for EC level {:?}",
        payload.len(),
        ec_level
    ))
}

/// Detects all QR codes within `image` using ZXing (`rxing`) with
/// smallest-span-first finder-trio pruning:
/// 1. `HybridBinarizer` (falling back to `GlobalHistogramBinarizer`): handles
///    standard dense QRs, circular-dot QRs (Chrome Dino, WeChat stylized),
///    center logos, and challenging local contrast.
/// 2. Optional 2x downscale pass on large full-screen captures when nothing
///    was found at native resolution (huge/soft QRs).
/// 3. Inverted-polarity pass when nothing was found in normal polarity
///    (dark-mode QRs).
pub fn detect_qr_codes(image: &CapturedGray, allow_downscale: bool) -> Vec<DetectedQr> {
    if image.width < 21 || image.height < 21 {
        return Vec::new();
    }

    let allow_single_fallback =
        !allow_downscale && image.width * image.height <= MAX_SINGLE_DETECTOR_FALLBACK_PIXELS;

    let mut found = run_rxing_pass(
        &image.luma,
        image.width,
        image.height,
        image.origin_x,
        image.origin_y,
        1,
        allow_single_fallback,
    );

    if allow_downscale && found.is_empty() && image.width >= 1200 && image.height >= 720 {
        let (dw, dh, down) = downsample_2x(&image.luma, image.width, image.height);
        let extra = run_rxing_pass(&down, dw, dh, image.origin_x, image.origin_y, 2, false);
        merge_dedup(&mut found, extra);
    }

    if found.is_empty() {
        let inverted: Vec<u8> = image.luma.iter().map(|&v| 255 - v).collect();
        let inv = run_rxing_pass(
            &inverted,
            image.width,
            image.height,
            image.origin_x,
            image.origin_y,
            1,
            allow_single_fallback,
        );
        merge_dedup(&mut found, inv);
    }

    found.sort_by_key(|q| (q.rect.left, q.rect.top));
    found
}

/// Low-latency ROI detector tuned for high-frequency animated QR tracking
/// (20-30 FPS). Tries the previously successful binarizer and polarity first
/// (~0.3-1.0ms on a tight ROI), falling back cleanly on contrast/theme changes.
pub fn detect_qr_codes_for_tracking(image: &CapturedGray, hint: &mut TrackHint) -> Vec<DetectedQr> {
    if image.width < 21 || image.height < 21 {
        return Vec::new();
    }

    let hints = rxing_decode_hints();
    let allow_single_fallback = image.width * image.height <= MAX_SINGLE_DETECTOR_FALLBACK_PIXELS;

    let primary_inv = hint.prefer_inverted;
    let primary_global = hint.prefer_global;

    // Lazy inverted buffer computed only if an inverted pass is actually attempted.
    let mut inverted_buf: Option<Vec<u8>> = None;

    let attempts = [
        (primary_inv, primary_global),
        (primary_inv, !primary_global),
        (!primary_inv, primary_global),
        (!primary_inv, !primary_global),
    ];

    for (inv, use_global) in attempts {
        let luma: &[u8] = if !inv {
            &image.luma
        } else {
            inverted_buf
                .get_or_insert_with(|| image.luma.iter().map(|&v| 255 - v).collect())
                .as_slice()
        };

        let found = run_rxing_single_binarizer(
            luma,
            image.width,
            image.height,
            image.origin_x,
            image.origin_y,
            1,
            use_global,
            allow_single_fallback,
            &hints,
        );
        if !found.is_empty() {
            hint.prefer_inverted = inv;
            hint.prefer_global = use_global;
            return found;
        }
    }

    Vec::new()
}

fn bitmatrix_to_qr_matrix(bits: &BitMatrix, mirrored: bool) -> Option<QrMatrix> {
    let w = bits.getWidth() as usize;
    let h = bits.getHeight() as usize;
    if w != h || !(21..=177).contains(&w) {
        return None;
    }
    let mut dark = Vec::with_capacity(w * w);
    for y in 0..w {
        for x in 0..w {
            let is_dark = if mirrored {
                bits.get(y as u32, x as u32)
            } else {
                bits.get(x as u32, y as u32)
            };
            dark.push(is_dark);
        }
    }
    Some(QrMatrix {
        modules_per_side: w,
        dark,
    })
}

fn rxing_decode_hints() -> DecodeHints {
    DecodeHints {
        TryHarder: Some(true),
        MinimumModuleSize: Some(1),
        CharacterSet: Some("UTF-8".into()),
        ..Default::default()
    }
}

fn run_rxing_pass(
    luma: &[u8],
    width: usize,
    height: usize,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
    allow_single_fallback: bool,
) -> Vec<DetectedQr> {
    let hints = rxing_decode_hints();

    let mut results = run_rxing_single_binarizer(
        luma,
        width,
        height,
        origin_x,
        origin_y,
        scale,
        false,
        allow_single_fallback,
        &hints,
    );

    if results.is_empty() {
        results = run_rxing_single_binarizer(
            luma,
            width,
            height,
            origin_x,
            origin_y,
            scale,
            true,
            allow_single_fallback,
            &hints,
        );
    }

    results
}

#[allow(clippy::too_many_arguments)]
fn run_rxing_single_binarizer(
    luma: &[u8],
    width: usize,
    height: usize,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
    use_global: bool,
    allow_single_fallback: bool,
    hints: &DecodeHints,
) -> Vec<DetectedQr> {
    let Ok(src) = Luma8LuminanceSource::new(luma.to_vec(), width as u32, height as u32) else {
        return Vec::new();
    };

    if use_global {
        let mut bitmap = BinaryBitmap::new(GlobalHistogramBinarizer::new(src));
        detect_rxing_bitmap(
            &mut bitmap,
            hints,
            origin_x,
            origin_y,
            scale,
            allow_single_fallback,
        )
    } else {
        let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(src));
        detect_rxing_bitmap(
            &mut bitmap,
            hints,
            origin_x,
            origin_y,
            scale,
            allow_single_fallback,
        )
    }
}

fn finder_info_span(info: &FinderPatternInfo) -> f32 {
    let tl: Point = info.getTopLeft().into();
    let tr: Point = info.getTopRight().into();
    let bl: Point = info.getBottomLeft().into();
    Point::distance(tl, tr) + Point::distance(tl, bl)
}

fn is_finder_used(used: &[(f32, f32, f32)], pt: Point) -> bool {
    used.iter()
        .any(|&(ux, uy, tol)| (ux - pt.x).hypot(uy - pt.y) <= tol)
}

fn detect_rxing_bitmap<B: Binarizer>(
    bitmap: &mut BinaryBitmap<B>,
    hints: &DecodeHints,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
    allow_single_fallback: bool,
) -> Vec<DetectedQr> {
    let matrix = bitmap.get_black_matrix();
    let started = Instant::now();
    let mut results = Vec::new();

    // Sort candidate finder triangles smallest-span first and retire each
    // finder pattern once decoded. On dense multi-QR pages (e.g. a 5x6 grid of
    // identical QRs), this prunes thousands of giant cross-QR false combinations
    // down to a few dozen real attempts (~15ms total on 2880x1920).
    let mut finder = MultiFinderPatternFinder::new(matrix, None);
    if let Ok(mut infos) = finder.findMulti(hints) {
        infos.sort_by(|a, b| finder_info_span(a).total_cmp(&finder_info_span(b)));

        let detector = Detector::new(matrix);
        let mut used_finders: Vec<(f32, f32, f32)> = Vec::new();
        let mut attempts = 0usize;

        for info in infos {
            let tl_fp = info.getTopLeft();
            let tr_fp = info.getTopRight();
            let bl_fp = info.getBottomLeft();
            let tl: Point = tl_fp.into();
            let tr: Point = tr_fp.into();
            let bl: Point = bl_fp.into();
            let tl_tol = (tl_fp.getEstimatedModuleSize() * 2.5).max(4.0);
            let tr_tol = (tr_fp.getEstimatedModuleSize() * 2.5).max(4.0);
            let bl_tol = (bl_fp.getEstimatedModuleSize() * 2.5).max(4.0);

            if is_finder_used(&used_finders, tl)
                || is_finder_used(&used_finders, tr)
                || is_finder_used(&used_finders, bl)
            {
                continue;
            }

            if attempts >= MAX_RXING_DECODE_ATTEMPTS || started.elapsed() >= RXING_PASS_TIME_BUDGET
            {
                break;
            }
            attempts += 1;

            let Ok(det) = detector.processFinderPatternInfo(info) else {
                continue;
            };
            if let Some(qr) = decode_rxing_detector_result(&det, hints, origin_x, origin_y, scale) {
                // Two distinct QR finder patterns (7x7 modules each) cannot
                // have centers closer than 7 modules, so 2.5*mod_size strictly
                // identifies the same physical finder without masking neighbors.
                used_finders.push((tl.x, tl.y, tl_tol));
                used_finders.push((tr.x, tr.y, tr_tol));
                used_finders.push((bl.x, bl.y, bl_tol));
                results.push(qr);
            }
        }
    }

    // For tight ROIs, fall back to single-QR `Detector::detect_with_hints` so
    // strongly perspective-skewed single QRs (>10% edge/angle skew) also decode.
    if results.is_empty()
        && allow_single_fallback
        && started.elapsed() < RXING_PASS_TIME_BUDGET
        && let Ok(det) = Detector::new(matrix).detect_with_hints(hints)
        && let Some(qr) = decode_rxing_detector_result(&det, hints, origin_x, origin_y, scale)
    {
        results.push(qr);
    }

    results
}

fn decode_rxing_detector_result(
    det: &QRCodeDetectorResult,
    hints: &DecodeHints,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
) -> Option<DetectedQr> {
    let bits = det.getBits();
    let decoded = decoder::qrcode_decoder::decode_bitmatrix_with_hints(bits, hints).ok()?;

    let byte_segments = decoded.getByteSegments();
    let text = decoded.getText();
    let payload = if !byte_segments.is_empty() && (text.is_empty() || text.contains('\u{FFFD}')) {
        let mut raw = Vec::new();
        for seg in byte_segments {
            raw.extend_from_slice(seg);
        }
        raw
    } else {
        text.as_bytes().to_vec()
    };
    if payload.is_empty() {
        return None;
    }

    let mut pts = det.getPoints().to_vec();
    let mut mirrored = decoded.getIsMirrored();
    if let Some(other) = decoded.getOther()
        && let Some(meta) = other.downcast_ref::<QRCodeDecoderMetaData>()
    {
        mirrored |= meta.isMirrored();
        meta.applyMirroredCorrection(&mut pts);
    }

    let has_sa = decoded.hasStructuredAppend();
    let frame_key = if has_sa {
        let mut key = Vec::with_capacity(6 + payload.len());
        key.extend_from_slice(b"\0SA:");
        key.push(decoded.getStructuredAppendSequenceNumber() as u8);
        key.push(decoded.getStructuredAppendParity() as u8);
        key.extend_from_slice(&payload);
        key
    } else {
        payload.clone()
    };

    let direct_matrix = if has_sa || payload.len() > 2000 {
        bitmatrix_to_qr_matrix(bits, mirrored)
    } else {
        None
    };

    if pts.len() < 3 {
        return None;
    }

    // ZXing result points order: [0] = bottom-left, [1] = top-left, [2] = top-right
    // (finder pattern centers, each inset 3.5 modules from the outer QR edge).
    let bl = (pts[0].x, pts[0].y);
    let tl = (pts[1].x, pts[1].y);
    let tr = (pts[2].x, pts[2].y);

    let modules = bits.getWidth().max(21) as f32;
    let offset = 3.5 / (modules - 7.0);

    let ux = tr.0 - tl.0;
    let uy = tr.1 - tl.1;
    let vx = bl.0 - tl.0;
    let vy = bl.1 - tl.1;
    let br = (tr.0 + vx, tr.1 + vy);

    let scale_f = scale as f32;
    let to_screen = |x: f32, y: f32| {
        (
            origin_x + (x * scale_f).round() as i32,
            origin_y + (y * scale_f).round() as i32,
        )
    };

    let corners = [
        to_screen(
            tl.0 - ux * offset - vx * offset,
            tl.1 - uy * offset - vy * offset,
        ),
        to_screen(
            tr.0 + ux * offset - vx * offset,
            tr.1 + uy * offset - vy * offset,
        ),
        to_screen(
            br.0 + ux * offset + vx * offset,
            br.1 + uy * offset + vy * offset,
        ),
        to_screen(
            bl.0 - ux * offset + vx * offset,
            bl.1 - uy * offset + vy * offset,
        ),
    ];

    let rect = corners_to_rect(corners);
    if rect.width() < 24 || rect.height() < 24 {
        return None;
    }

    Some(DetectedQr {
        rect,
        corners,
        payload,
        frame_key,
        direct_matrix,
    })
}

fn corners_to_rect(corners: [(i32, i32); 4]) -> ScreenRect {
    let left = corners.iter().map(|p| p.0).min().unwrap_or(0);
    let right = corners.iter().map(|p| p.0).max().unwrap_or(0);
    let top = corners.iter().map(|p| p.1).min().unwrap_or(0);
    let bottom = corners.iter().map(|p| p.1).max().unwrap_or(0);
    ScreenRect {
        left,
        top,
        right: right.max(left + 1),
        bottom: bottom.max(top + 1),
    }
}

fn merge_dedup(base: &mut Vec<DetectedQr>, extra: Vec<DetectedQr>) {
    for candidate in extra {
        let duplicate = base.iter().any(|existing| {
            existing.rect.iou(candidate.rect) > 0.35
                || (existing.payload == candidate.payload
                    && existing
                        .rect
                        .contains(candidate.rect.center().0, candidate.rect.center().1))
        });

        if !duplicate {
            base.push(candidate);
        }
    }
}

fn downsample_2x(luma: &[u8], width: usize, height: usize) -> (usize, usize, Vec<u8>) {
    let dw = width / 2;
    let dh = height / 2;
    let mut out = Vec::with_capacity(dw * dh);

    for y in 0..dh {
        let r0 = (y * 2) * width;
        let r1 = (y * 2 + 1) * width;
        for x in 0..dw {
            let c0 = x * 2;
            let sum = u32::from(luma[r0 + c0])
                + u32::from(luma[r0 + c0 + 1])
                + u32::from(luma[r1 + c0])
                + u32::from(luma[r1 + c0 + 1]);
            out.push((sum >> 2) as u8);
        }
    }

    (dw, dh, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn paint_qr_into_gray(
        canvas: &mut [u8],
        canvas_w: usize,
        x0: usize,
        y0: usize,
        module_px: usize,
        quiet_modules: usize,
        matrix: &QrMatrix,
        invert: bool,
        circular_dots: bool,
    ) {
        let total_mods = matrix.modules_per_side + quiet_modules * 2;
        let bg = if invert { 16u8 } else { 255u8 };
        let fg = if invert { 245u8 } else { 0u8 };
        let side = matrix.modules_per_side;

        let is_finder = |mx: usize, my: usize| {
            (mx < 7 && my < 7) || (mx >= side - 7 && my < 7) || (mx < 7 && my >= side - 7)
        };

        for my in 0..total_mods {
            for mx in 0..total_mods {
                let in_code = mx >= quiet_modules
                    && my >= quiet_modules
                    && mx < quiet_modules + side
                    && my < quiet_modules + side;
                let cmx = mx.saturating_sub(quiet_modules);
                let cmy = my.saturating_sub(quiet_modules);
                let dark = in_code && matrix.is_dark(cmx, cmy);
                let use_dot = circular_dots && dark && !is_finder(cmx, cmy);

                let center = (module_px as f32) * 0.5;
                let dot_r = (module_px as f32) * 0.40;

                for dy in 0..module_px {
                    for dx in 0..module_px {
                        let px = x0 + mx * module_px + dx;
                        let py = y0 + my * module_px + dy;
                        let pixel_dark = if use_dot {
                            let ddx = dx as f32 + 0.5 - center;
                            let ddy = dy as f32 + 0.5 - center;
                            (ddx * ddx + ddy * ddy).sqrt() <= dot_r
                        } else {
                            dark
                        };
                        canvas[py * canvas_w + px] = if pixel_dark { fg } else { bg };
                    }
                }
            }
        }
    }

    #[test]
    fn round_trip_multiple_qrs_on_wide_screen() {
        let w = 1600;
        let h = 900;
        let mut luma = vec![42u8; w * h];

        let p1 = b"https://weixin.qq.com/x/example-login-token-123456".to_vec();
        let p2 = "wxp://f2f0测试中文支付二维码_987654".as_bytes().to_vec();

        let m1 = encode_qr(&p1).expect("encode p1");
        let m2 = encode_qr(&p2).expect("encode p2");

        paint_qr_into_gray(&mut luma, w, 140, 200, 6, 4, &m1, false, false);
        paint_qr_into_gray(&mut luma, w, 1020, 320, 7, 4, &m2, false, false);

        let img = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            luma,
        };

        let detected = detect_qr_codes(&img, true);
        assert_eq!(detected.len(), 2);
        assert_eq!(detected[0].payload, p1);
        assert_eq!(detected[1].payload, p2);
        assert!(detected[0].rect.left >= 140 && detected[0].rect.left < 200);
        assert!(detected[1].rect.left >= 1020 && detected[1].rect.left < 1090);
    }

    #[test]
    fn detects_inverted_dark_mode_qr() {
        let w = 480;
        let h = 480;
        let mut luma = vec![20u8; w * h];
        let payload = b"otpauth://totp/Example:alice?secret=JBSWY3DPEHPK3PXP".to_vec();
        let matrix = encode_qr(&payload).expect("encode");

        paint_qr_into_gray(&mut luma, w, 80, 80, 6, 4, &matrix, true, false);

        let img = CapturedGray {
            origin_x: 100,
            origin_y: 50,
            width: w,
            height: h,
            luma,
        };

        let detected = detect_qr_codes(&img, false);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].payload, payload);
        assert!(detected[0].rect.left >= 180);
        assert!(detected[0].rect.top >= 130);
    }

    #[test]
    fn detects_circular_dot_styled_qr_like_chrome_dino() {
        let w = 800;
        let h = 600;
        let mut luma = vec![32u8; w * h];
        let payload = b"https://www.bilibili.com/".to_vec();
        let matrix = encode_qr(&payload).expect("encode");

        paint_qr_into_gray(&mut luma, w, 200, 120, 8, 4, &matrix, false, true);

        let img = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            luma,
        };

        let detected = detect_qr_codes(&img, true);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].payload, payload);
    }

    #[test]
    fn round_trips_raw_non_utf8_binary_qr_and_fast_tracking_hint() {
        let w = 420;
        let h = 420;
        let mut luma = vec![24u8; w * h];
        // Arbitrary non-UTF-8 binary frame (e.g. raw fountain-code / binary transfer chunk)
        let binary_payload: Vec<u8> = (0u8..=255).step_by(3).collect();
        let matrix = encode_qr(&binary_payload).expect("encode binary");

        paint_qr_into_gray(&mut luma, w, 60, 60, 6, 4, &matrix, false, false);
        let img = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            luma,
        };

        // Full detect must preserve exact non-UTF-8 bytes without U+FFFD mangling
        let full = detect_qr_codes(&img, false);
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].payload, binary_payload);

        // Fast tracking must preserve exact bytes and remember hybrid + normal polarity
        let mut hint = TrackHint::default();
        let tracked = detect_qr_codes_for_tracking(&img, &mut hint);
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].payload, binary_payload);
        assert_eq!(tracked[0].frame_key, full[0].frame_key);
        assert!(!hint.prefer_global);
        assert!(!hint.prefer_inverted);

        // Dark-mode inverted frame updates TrackHint automatically
        let mut inv_luma = vec![20u8; w * h];
        paint_qr_into_gray(&mut inv_luma, w, 60, 60, 6, 4, &matrix, true, false);
        let inv_img = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            luma: inv_luma,
        };
        let inv_tracked = detect_qr_codes_for_tracking(&inv_img, &mut hint);
        assert_eq!(inv_tracked.len(), 1);
        assert_eq!(inv_tracked[0].payload, binary_payload);
        assert!(hint.prefer_inverted);
    }

    #[test]
    fn detects_dense_grid_of_twenty_identical_size_qrs_without_hang() {
        let w = 1400;
        let h = 1100;
        let mut luma = vec![245u8; w * h];

        let cols = 5usize;
        let rows = 4usize;
        let cell_w = 240usize;
        let cell_h = 240usize;

        for r in 0..rows {
            for c in 0..cols {
                let id = r * cols + c + 1;
                let payload = format!("GRID-{id:02}");
                let matrix = encode_qr(payload.as_bytes()).expect("encode grid qr");
                paint_qr_into_gray(
                    &mut luma,
                    w,
                    80 + c * cell_w,
                    60 + r * cell_h,
                    6,
                    3,
                    &matrix,
                    false,
                    false,
                );
            }
        }

        let img = CapturedGray {
            origin_x: 0,
            origin_y: 0,
            width: w,
            height: h,
            luma,
        };
        let started = Instant::now();
        let detected = detect_qr_codes(&img, true);
        assert_eq!(detected.len(), cols * rows);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "dense 20-QR grid took {:?}",
            started.elapsed()
        );
    }
}

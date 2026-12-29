use crate::{capture::CapturedGray, display::ScreenRect};
use anyhow::{Result, anyhow};
use qrcode::{Color, EcLevel, QrCode, Version, bits::Bits};
use rxing::{
    Binarizer, BinaryBitmap, DecodeHints, Luma8LuminanceSource,
    common::{BitMatrix, DetectorRXingResult, GlobalHistogramBinarizer, HybridBinarizer},
    multi::qrcode::detector::MultiDetector,
    qrcode::decoder::{self, QRCodeDecoderMetaData},
};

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

/// Remembers which decoder & polarity succeeded on the previous frame so
/// high-frequency animated QR tracking hits the fastest pass immediately.
#[derive(Debug, Clone, Copy, Default)]
pub struct TrackHint {
    pub prefer_rxing: bool,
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

/// Detects all QR codes within `image` using a hybrid pipeline:
/// 1. `rqrr` (quirc): fast and sharp on standard dense desktop QR codes.
/// 2. `rxing` (ZXing `MultiDetector` + `HybridBinarizer`, with `GlobalHistogramBinarizer`
///    fallback): handles circular-dot QRs (Chrome Dino, WeChat stylized), center logos,
///    and challenging contrast.
/// 3. Optional 2x downscale pass on large full-screen captures for huge/soft QRs.
/// 4. Inverted-polarity pass when nothing was found in normal polarity (dark-mode QRs).
pub fn detect_qr_codes(image: &CapturedGray, allow_downscale: bool) -> Vec<DetectedQr> {
    if image.width < 21 || image.height < 21 {
        return Vec::new();
    }

    // Run ZXing MultiDetector first: ~10ms on 3840x1080 and handles stylized
    // circular-dot / center-logo QR codes (Chrome Dino, WeChat, Alipay) cleanly.
    let mut found = run_rxing_pass(
        &image.luma,
        image.width,
        image.height,
        image.origin_x,
        image.origin_y,
        1,
    );

    // Run rqrr (quirc) as a complementary pass on full-screen scans (or as ROI
    // fallback) so dense/perspective-skewed standard QR codes are also caught.
    if allow_downscale || found.is_empty() {
        let rq_found = run_rqrr_pass(
            &image.luma,
            image.width,
            image.height,
            image.origin_x,
            image.origin_y,
            1,
        );
        merge_dedup(&mut found, rq_found);
    }

    if allow_downscale && found.is_empty() && image.width >= 1200 && image.height >= 720 {
        let (dw, dh, down) = downsample_2x(&image.luma, image.width, image.height);
        let extra_rx = run_rxing_pass(&down, dw, dh, image.origin_x, image.origin_y, 2);
        merge_dedup(&mut found, extra_rx);

        if found.is_empty() {
            let extra_rq = run_rqrr_pass(&down, dw, dh, image.origin_x, image.origin_y, 2);
            merge_dedup(&mut found, extra_rq);
        }
    }

    if found.is_empty() {
        let inverted: Vec<u8> = image.luma.iter().map(|&v| 255 - v).collect();
        let inv_rx = run_rxing_pass(
            &inverted,
            image.width,
            image.height,
            image.origin_x,
            image.origin_y,
            1,
        );
        merge_dedup(&mut found, inv_rx);

        if found.is_empty() {
            let inv_rq = run_rqrr_pass(
                &inverted,
                image.width,
                image.height,
                image.origin_x,
                image.origin_y,
                1,
            );
            merge_dedup(&mut found, inv_rq);
        }
    }

    found.sort_by_key(|q| (q.rect.left, q.rect.top));
    found
}

/// Low-latency ROI detector tuned for high-frequency animated QR tracking
/// (20-30 FPS). Tries the fastest matching engine (`rqrr` by default, ~1-2ms
/// on a tight ROI) and previously observed polarity first, only falling back to
/// `rxing` or inverted polarity when needed.
pub fn detect_qr_codes_for_tracking(image: &CapturedGray, hint: &mut TrackHint) -> Vec<DetectedQr> {
    if image.width < 21 || image.height < 21 {
        return Vec::new();
    }

    let try_pass = |luma: &[u8], use_rxing: bool| -> Vec<DetectedQr> {
        if use_rxing {
            run_rxing_pass(
                luma,
                image.width,
                image.height,
                image.origin_x,
                image.origin_y,
                1,
            )
        } else {
            run_rqrr_pass(
                luma,
                image.width,
                image.height,
                image.origin_x,
                image.origin_y,
                1,
            )
        }
    };

    let primary_inv = hint.prefer_inverted;
    let primary_rx = hint.prefer_rxing;

    // Lazy inverted buffer computed only if an inverted pass is actually attempted.
    let mut inverted_buf: Option<Vec<u8>> = None;

    let attempts = [
        (primary_inv, primary_rx),
        (primary_inv, !primary_rx),
        (!primary_inv, primary_rx),
        (!primary_inv, !primary_rx),
    ];

    for (inv, use_rxing) in attempts {
        let luma: &[u8] = if !inv {
            &image.luma
        } else {
            inverted_buf
                .get_or_insert_with(|| image.luma.iter().map(|&v| 255 - v).collect())
                .as_slice()
        };
        let found = try_pass(luma, use_rxing);
        if !found.is_empty() {
            hint.prefer_inverted = inv;
            hint.prefer_rxing = use_rxing;
            return found;
        }
    }

    Vec::new()
}

fn run_rqrr_pass(
    luma: &[u8],
    width: usize,
    height: usize,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
) -> Vec<DetectedQr> {
    let mut prepared =
        rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| luma[y * width + x]);

    let grids = prepared.detect_grids();
    let mut results = Vec::new();

    for grid in grids {
        let mut payload = Vec::new();
        if grid.decode_to(&mut payload).is_err() || payload.is_empty() {
            continue;
        }

        let pts = grid.bounds;
        let corners = [
            (origin_x + pts[0].x * scale, origin_y + pts[0].y * scale),
            (origin_x + pts[1].x * scale, origin_y + pts[1].y * scale),
            (origin_x + pts[2].x * scale, origin_y + pts[2].y * scale),
            (origin_x + pts[3].x * scale, origin_y + pts[3].y * scale),
        ];

        let rect = corners_to_rect(corners);
        if rect.width() < 24 || rect.height() < 24 {
            continue;
        }

        let direct_matrix = if payload.len() > 2000 {
            rqrr_grid_to_qr_matrix(&grid.grid)
        } else {
            None
        };
        let frame_key = payload.clone();

        results.push(DetectedQr {
            rect,
            corners,
            payload,
            frame_key,
            direct_matrix,
        });
    }

    results
}

fn rqrr_grid_to_qr_matrix<G: rqrr::BitGrid>(grid: &G) -> Option<QrMatrix> {
    let side = grid.size();
    if !(21..=177).contains(&side) {
        return None;
    }
    let mut dark = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            dark.push(grid.bit(y, x));
        }
    }
    Some(QrMatrix {
        modules_per_side: side,
        dark,
    })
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

fn run_rxing_pass(
    luma: &[u8],
    width: usize,
    height: usize,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
) -> Vec<DetectedQr> {
    let hints = DecodeHints {
        TryHarder: Some(true),
        CharacterSet: Some("UTF-8".into()),
        ..Default::default()
    };

    let mut results = Vec::new();
    if let Ok(src) = Luma8LuminanceSource::new(luma.to_vec(), width as u32, height as u32) {
        let mut hybrid = BinaryBitmap::new(HybridBinarizer::new(src));
        results = detect_rxing_bitmap(&mut hybrid, &hints, origin_x, origin_y, scale);
    }

    if results.is_empty()
        && let Ok(src) = Luma8LuminanceSource::new(luma.to_vec(), width as u32, height as u32)
    {
        let mut global = BinaryBitmap::new(GlobalHistogramBinarizer::new(src));
        results = detect_rxing_bitmap(&mut global, &hints, origin_x, origin_y, scale);
    }

    results
}

fn detect_rxing_bitmap<B: Binarizer>(
    bitmap: &mut BinaryBitmap<B>,
    hints: &DecodeHints,
    origin_x: i32,
    origin_y: i32,
    scale: i32,
) -> Vec<DetectedQr> {
    let matrix = bitmap.get_black_matrix();

    let Ok(detector_results) = MultiDetector::new(matrix).detectMulti(hints) else {
        return Vec::new();
    };

    let mut results = Vec::new();
    for det in detector_results {
        let bits = det.getBits();
        let Ok(decoded) = decoder::qrcode_decoder::decode_bitmatrix_with_hints(bits, hints) else {
            // Skip false-positive finder trios on busy desktop screenshots instead
            // of aborting the whole multi-detection loop.
            continue;
        };

        let byte_segments = decoded.getByteSegments();
        let text = decoded.getText();
        let payload = if !byte_segments.is_empty() && (text.is_empty() || text.contains('\u{FFFD}'))
        {
            let mut raw = Vec::new();
            for seg in byte_segments {
                raw.extend_from_slice(seg);
            }
            raw
        } else {
            text.as_bytes().to_vec()
        };
        if payload.is_empty() {
            continue;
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
            continue;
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
            continue;
        }

        results.push(DetectedQr {
            rect,
            corners,
            payload,
            frame_key,
            direct_matrix,
        });
    }

    results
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

        // Full detect (rxing-first) must preserve exact non-UTF-8 bytes without U+FFFD mangling
        let full = detect_qr_codes(&img, false);
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].payload, binary_payload);

        // Fast tracking (rqrr-first) must also preserve exact bytes and remember rqrr + normal
        let mut hint = TrackHint::default();
        let tracked = detect_qr_codes_for_tracking(&img, &mut hint);
        assert_eq!(tracked.len(), 1);
        assert_eq!(tracked[0].payload, binary_payload);
        assert_eq!(tracked[0].frame_key, full[0].frame_key);
        assert!(!hint.prefer_rxing);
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
}

use crate::display::ScreenRect;
use anyhow::{Context, Result, bail};
use std::{mem::size_of, ptr};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};

#[derive(Debug, Clone)]
pub struct CapturedGray {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: usize,
    pub height: usize,
    pub luma: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedBgra {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: usize,
    pub height: usize,
    pub bgra: Vec<u8>,
}

impl CapturedBgra {
    pub fn to_gray(&self) -> CapturedGray {
        let mut luma = Vec::with_capacity(self.width * self.height);
        for px in self.bgra.as_chunks::<4>().0 {
            let b = u32::from(px[0]);
            let g = u32::from(px[1]);
            let r = u32::from(px[2]);
            luma.push(((77 * r + 150 * g + 29 * b) >> 8) as u8);
        }
        CapturedGray {
            origin_x: self.origin_x,
            origin_y: self.origin_y,
            width: self.width,
            height: self.height,
            luma,
        }
    }
}

struct ScreenDc(HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Releases the screen DC acquired via GetDC(None).
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

struct MemDc(HDC);

impl Drop for MemDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Deletes memory DC created via CreateCompatibleDC.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Deletes bitmap created via CreateDIBSection.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

/// Captures a physical screen rectangle into a contiguous 32-bit BGRA buffer
/// (alpha channel forced opaque `255` for clean display compositing).
pub fn capture_rect_bgra(rect: ScreenRect) -> Result<CapturedBgra> {
    let width = rect.width();
    let height = rect.height();
    if width <= 0 || height <= 0 {
        bail!("cannot capture empty rectangle: {:?}", rect);
    }

    // SAFETY: Standard GDI screen capture into a top-down 32-bit DIB section.
    unsafe {
        let screen_dc = ScreenDc(GetDC(None));
        if screen_dc.0.is_invalid() {
            bail!("GetDC(None) failed");
        }

        let mem_dc = MemDc(CreateCompatibleDC(Some(screen_dc.0)));
        if mem_dc.0.is_invalid() {
            bail!("CreateCompatibleDC failed");
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let dib = CreateDIBSection(Some(screen_dc.0), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .context("CreateDIBSection failed")?;
        let dib = OwnedBitmap(dib);

        if bits.is_null() {
            bail!("CreateDIBSection returned null pixel buffer");
        }

        let old = SelectObject(mem_dc.0, HGDIOBJ(dib.0.0));
        let blt = BitBlt(
            mem_dc.0,
            0,
            0,
            width,
            height,
            Some(screen_dc.0),
            rect.left,
            rect.top,
            SRCCOPY | CAPTUREBLT,
        );
        let _ = SelectObject(mem_dc.0, old);
        blt.context("BitBlt screen capture failed")?;

        let pixel_count = (width as usize) * (height as usize);
        let raw = std::slice::from_raw_parts(bits.cast::<u8>(), pixel_count * 4);
        let mut bgra = raw.to_vec();
        for px in bgra.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }

        Ok(CapturedBgra {
            origin_x: rect.left,
            origin_y: rect.top,
            width: width as usize,
            height: height as usize,
            bgra,
        })
    }
}

/// Captures a physical screen rectangle directly into a contiguous 8-bit
/// grayscale buffer. Windows with `WDA_EXCLUDEFROMCAPTURE` (such as our own
/// overlay) are automatically excluded by DWM while layered popups are captured.
pub fn capture_rect_gray(rect: ScreenRect) -> Result<CapturedGray> {
    let bgra = capture_rect_bgra(rect)?;
    Ok(bgra.to_gray())
}

use crate::{
    canvas::{Surface, render_cast_surface},
    display::ScreenRect,
    elevation::wide,
    overlay::WM_APP_STOP_CAST,
    qr::QrMatrix,
};
use anyhow::{Context, Result};
use std::{mem::size_of, sync::Once};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint,
            InvalidateRect, PAINTSTRUCT, SetDIBitsToDevice, UpdateWindow,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{
            CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
            GetWindowLongPtrW, HWND_TOPMOST, MA_NOACTIVATE, PostMessageW, RegisterClassW,
            SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetWindowDisplayAffinity,
            SetWindowLongPtrW, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WM_ERASEBKGND,
            WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_PAINT, WM_RBUTTONUP, WNDCLASSW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        },
    },
    core::PCWSTR,
};

const CAST_WINDOW_CLASS: &str = "VRCompanionCastWindow";
static REGISTER_CAST_CLASS: Once = Once::new();

fn ensure_cast_class_registered() {
    REGISTER_CAST_CLASS.call_once(|| {
        // SAFETY: Registers the QR cast window class once for the process lifetime.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let name = wide(CAST_WINDOW_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(cast_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        }
    });
}

struct CastWindowState {
    owner: HWND,
    click_to_dismiss: bool,
    surface: Surface,
}

/// Full-screen non-activating QR display window placed on the Surface internal
/// monitor (or a centered floating preview when testing on a desktop without an
/// internal panel).
pub struct CastWindow {
    hwnd: HWND,
    width: usize,
    height: usize,
    target_qr_px: usize,
}

impl CastWindow {
    pub fn show(
        owner: HWND,
        rect: ScreenRect,
        matrix: &QrMatrix,
        target_qr_px: usize,
        click_to_dismiss: bool,
    ) -> Result<Self> {
        ensure_cast_class_registered();

        let width = rect.width().max(64) as usize;
        let height = rect.height().max(64) as usize;
        let class_name = wide(CAST_WINDOW_CLASS);

        // SAFETY: Creates a borderless topmost non-activating window covering `rect`.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                rect.left,
                rect.top,
                width as i32,
                height as i32,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .context("create Surface QR cast window")?
        };

        // Exclude from capture in case fallback preview shares the source monitor.
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }

        let surface = render_cast_surface(width, height, matrix, target_qr_px);
        let state = Box::new(CastWindowState {
            owner,
            click_to_dismiss,
            surface,
        });
        let raw = Box::into_raw(state);

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                width as i32,
                height as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
        }

        Ok(Self {
            hwnd,
            width,
            height,
            target_qr_px,
        })
    }

    pub fn update_qr(&mut self, matrix: &QrMatrix) {
        if self.hwnd.is_invalid() {
            return;
        }
        let next = render_cast_surface(self.width, self.height, matrix, self.target_qr_px);

        // SAFETY: Runs on the UI thread owning this HWND; swaps rendered pixel buffer.
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut CastWindowState;
            if !ptr.is_null() {
                (*ptr).surface = next;
                let _ = InvalidateRect(Some(self.hwnd), None, false);
                let _ = UpdateWindow(self.hwnd);
            }
        }
    }
}

impl Drop for CastWindow {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

unsafe extern "system" fn cast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CastWindowState };

    if msg == WM_NCDESTROY {
        if !ptr.is_null() {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    let state = unsafe { &mut *ptr };

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            // SAFETY: Standard BeginPaint / SetDIBitsToDevice / EndPaint.
            unsafe {
                let hdc = BeginPaint(hwnd, &mut ps);
                let w = state.surface.width as i32;
                let h = state.surface.height as i32;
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
                let _ = SetDIBitsToDevice(
                    hdc,
                    0,
                    0,
                    w as u32,
                    h as u32,
                    0,
                    0,
                    0,
                    h as u32,
                    state.surface.bgra.as_ptr().cast(),
                    &bmi,
                    DIB_RGB_COLORS,
                );
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP if state.click_to_dismiss => {
            unsafe {
                let _ = PostMessageW(Some(state.owner), WM_APP_STOP_CAST, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

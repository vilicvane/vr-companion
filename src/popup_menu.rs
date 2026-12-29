//! Native Windows 11 DWM-rounded popup menu with deterministic CJK font linking.
//!
//! Why not Win32 `HMENU` (`TrackPopupMenuEx`)?
//! - Standard `MF_STRING` `HMENU` hardcodes `Segoe UI`, whose `FontLink` table on
//!   English Windows 11 mixes Japanese `Meiryo UI` with `Microsoft YaHei UI`.
//! - Switching any `HMENU` item to `MFT_OWNERDRAW` causes Windows 11 to drop the
//!   outer `#32768` menu window back to classic Win32 sharp corners, light-gray
//!   background, and asymmetric non-client padding.
//!
//! Instead, this module renders a lightweight native `WS_POPUP` menu backed by
//! Windows 11 DWM (`DWMWCP_ROUND` 8 DIP rounded corners + native DWM shadow +
//! 1px `DWMWA_BORDER_COLOR`), exact `SPI_GETNONCLIENTMETRICS.lfMenuFont` sizing,
//! symmetric 4 DIP outer padding with concentric 4 DIP hover pills (`8 - 4 = 4`),
//! and `Segoe Fluent Icons` checkmarks.

use crate::{
    canvas::{Rgba, Surface},
    elevation::wide,
};
use std::{
    mem::size_of,
    sync::{
        Once,
        atomic::{AtomicBool, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::{
            Dwm::{
                DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
            },
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
                CreateCompatibleBitmap, CreateCompatibleDC, CreateFontIndirectW, CreatePen,
                DEFAULT_CHARSET, DIB_RGB_COLORS, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
                DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
                GGI_MARK_NONEXISTING_GLYPHS, GetDC, GetGlyphIndicesW, GetMonitorInfoW,
                GetTextExtentPoint32W, HFONT, HGDIOBJ, InvalidateRect, LOGFONTW, LineTo,
                MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MoveToEx, PAINTSTRUCT,
                PS_SOLID, ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetDIBitsToDevice,
                SetTextColor, TRANSPARENT,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::SystemParametersInfoForDpi,
            Input::KeyboardAndMouse::{
                TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_ESCAPE, VK_RETURN,
                VK_SPACE, VK_UP,
            },
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                DispatchMessageW, GWLP_USERDATA, GetClientRect, GetMessageW, GetWindowLongPtrW,
                IDC_ARROW, LoadCursorW, MSG, NONCLIENTMETRICSW, PostQuitMessage, RegisterClassW,
                SPI_GETNONCLIENTMETRICS, SW_SHOW, SetForegroundWindow, SetWindowLongPtrW,
                ShowWindow, TranslateMessage, WA_INACTIVE, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN,
                WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT,
                WM_RBUTTONDOWN, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
            },
        },
    },
    core::{BOOL, PCWSTR},
};

const POPUP_MENU_CLASS: &str = "VRCompanionPopupMenu";
const WM_MOUSELEAVE: u32 = 0x02A3;
static REGISTER_POPUP_CLASS: Once = Once::new();
static POPUP_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);

struct PopupActiveGuard;

impl PopupActiveGuard {
    fn acquire() -> Option<Self> {
        POPUP_MENU_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for PopupActiveGuard {
    fn drop(&mut self) {
        POPUP_MENU_ACTIVE.store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone)]
pub enum PopupEntry {
    Item {
        id: usize,
        label: String,
        checked: bool,
        font_face: &'static str,
    },
    Separator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupTheme {
    /// Windows 11 dark taskbar / tray flyout (`#2C2C2C` surface, `#383838` hover).
    FluentDark,
    /// Windows 11 light taskbar / tray flyout (`#F9F9F9` surface, `#EFEFEF` hover).
    FluentLight,
    /// IBM Carbon Gray 90 dropdown matching the Settings window (`#262626` surface).
    CarbonDark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAlign {
    /// Anchor is the bottom-left corner (tray menus opening upward from cursor).
    BottomLeft,
    /// Anchor is the top-left corner (dropdowns opening downward from a button).
    TopLeft,
}

#[derive(Clone, Copy)]
struct ThemeColors {
    dark: bool,
    bg: Rgba,
    border_dwm: COLORREF,
    hover_bg: Rgba,
    press_bg: Rgba,
    sep: Rgba,
    fg: COLORREF,
}

impl PopupTheme {
    const fn colors(self) -> ThemeColors {
        match self {
            Self::FluentDark => ThemeColors {
                dark: true,
                bg: Rgba::new(44, 44, 44, 255), // #2C2C2C Win11 Dark menu
                border_dwm: rgb(64, 64, 64),    // #404040 subtle dark rim
                hover_bg: Rgba::new(58, 58, 58, 255), // #3A3A3A native Win11 hover
                press_bg: Rgba::new(51, 51, 51, 255), // #333333 pressed
                sep: Rgba::new(66, 66, 66, 255), // #424242 hairline
                fg: rgb(255, 255, 255),         // #FFFFFF
            },
            Self::FluentLight => ThemeColors {
                dark: false,
                bg: Rgba::new(249, 249, 249, 255), // #F9F9F9 Win11 Light menu
                border_dwm: rgb(224, 224, 224),    // #E0E0E0 subtle light rim
                hover_bg: Rgba::new(238, 238, 238, 255), // #EEEEEE native Win11 hover
                press_bg: Rgba::new(230, 230, 230, 255), // #E6E6E6 pressed
                sep: Rgba::new(229, 229, 229, 255), // #E5E5E5 hairline
                fg: rgb(26, 26, 26),               // #1A1A1A
            },
            Self::CarbonDark => ThemeColors {
                dark: true,
                bg: Rgba::new(38, 38, 38, 255), // #262626 Carbon Gray 90
                border_dwm: rgb(66, 66, 66),    // #424242
                hover_bg: Rgba::new(57, 57, 57, 255), // #393939 Carbon Gray 80
                press_bg: Rgba::new(48, 48, 48, 255), // #303030
                sep: Rgba::new(57, 57, 57, 255), // #393939
                fg: rgb(244, 244, 244),         // #F4F4F4 Carbon Gray 10
            },
        }
    }
}

struct RowLayout {
    entry_index: usize,
    top: i32,
    bottom: i32,
    selectable: bool,
}

struct PopupState {
    items: Vec<PopupEntry>,
    rows: Vec<RowLayout>,
    scale: f32,
    pad_px: i32,
    colors: ThemeColors,
    base_logfont: LOGFONTW,
    hovered: Option<usize>,
    pressed: Option<usize>,
    tracking_leave: bool,
    armed: bool,
    chosen: Option<usize>,
    done: bool,
}

impl PopupState {
    fn hit_test(&self, x: i32, y: i32, width: i32) -> Option<usize> {
        if x < self.pad_px || x >= width - self.pad_px {
            return None;
        }
        self.rows
            .iter()
            .position(|row| row.selectable && y >= row.top && y < row.bottom)
    }

    fn move_selection(&mut self, delta: isize) {
        let selectable: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, r)| r.selectable.then_some(idx))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let next = match self
            .hovered
            .and_then(|h| selectable.iter().position(|&i| i == h))
        {
            Some(pos) => {
                let len = selectable.len() as isize;
                selectable[(pos as isize + delta).rem_euclid(len) as usize]
            }
            None => {
                if delta >= 0 {
                    selectable[0]
                } else {
                    *selectable.last().unwrap()
                }
            }
        };
        self.hovered = Some(next);
    }

    fn activate_row(&mut self, row_idx: usize) {
        if let Some(row) = self.rows.get(row_idx)
            && row.selectable
            && let Some(PopupEntry::Item { id, .. }) = self.items.get(row.entry_index)
        {
            self.chosen = Some(*id);
            self.done = true;
        }
    }
}

fn ensure_popup_class_registered() {
    REGISTER_POPUP_CLASS.call_once(|| {
        // SAFETY: Registers popup menu class once. Intentionally omits
        // `CS_DROPSHADOW` because Windows 11 DWM provides native rounded
        // shadows automatically when `DWMWCP_ROUND` is applied.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class_w = wide(POPUP_MENU_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(popup_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        }
    });
}

fn native_menu_logfont(dpi: u32) -> LOGFONTW {
    let mut ncm = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            ncm.cbSize,
            Some((&mut ncm as *mut NONCLIENTMETRICSW).cast()),
            0,
            dpi.max(96),
        )
    }
    .is_ok();

    if ok && ncm.lfMenuFont.lfHeight != 0 {
        let mut lf = ncm.lfMenuFont;
        lf.lfQuality = CLEARTYPE_QUALITY;
        lf
    } else {
        let scale = dpi.max(96) as f32 / 96.0;
        LOGFONTW {
            lfHeight: -((12.0 * scale).round() as i32),
            lfWeight: 400,
            lfCharSet: DEFAULT_CHARSET,
            lfQuality: CLEARTYPE_QUALITY,
            ..Default::default()
        }
    }
}

/// Displays a Windows 11 DWM-rounded popup menu anchored at `anchor`, returning
/// the selected item's `id` or `None` if dismissed.
pub fn show_popup_menu(
    owner: HWND,
    items: Vec<PopupEntry>,
    anchor: (i32, i32),
    align: PopupAlign,
    dpi: u32,
    theme: PopupTheme,
    min_width_dip: f32,
) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    let _guard = PopupActiveGuard::acquire()?;
    ensure_popup_class_registered();

    let dpi = dpi.max(96);
    let scale = dpi as f32 / 96.0;
    let s = |dip: f32| (dip * scale).round() as i32;

    let base_logfont = native_menu_logfont(dpi);
    let pad_px = s(4.0).max(2); // Uniform 4 DIP on all 4 edges -> concentric 4 DIP hover pills inside 8 DIP DWM corners
    let row_h = s(28.0);
    let sep_h = s(9.0);
    let item_text_left = s(28.0);
    let item_text_right = s(14.0);
    let min_w = if min_width_dip > 0.0 {
        s(min_width_dip)
    } else {
        s(120.0)
    };

    // Measure tight native width from actual text extents.
    let mut max_item_w = 0i32;
    for entry in &items {
        if let PopupEntry::Item {
            label, font_face, ..
        } = entry
        {
            let tw = measure_text_width(owner, label, &base_logfont, font_face) as i32;
            max_item_w = max_item_w.max(item_text_left + tw + item_text_right);
        }
    }
    let menu_w = (pad_px * 2 + max_item_w).max(min_w);

    let mut rows = Vec::with_capacity(items.len());
    let mut y = pad_px;
    for (idx, entry) in items.iter().enumerate() {
        match entry {
            PopupEntry::Item { .. } => {
                rows.push(RowLayout {
                    entry_index: idx,
                    top: y,
                    bottom: y + row_h,
                    selectable: true,
                });
                y += row_h;
            }
            PopupEntry::Separator => {
                rows.push(RowLayout {
                    entry_index: idx,
                    top: y,
                    bottom: y + sep_h,
                    selectable: false,
                });
                y += sep_h;
            }
        }
    }
    let menu_h = y + pad_px;

    let (ax, ay) = anchor;
    let (raw_x, raw_y) = match align {
        PopupAlign::BottomLeft => (ax, ay - menu_h),
        PopupAlign::TopLeft => (ax, ay),
    };

    // Clamp cleanly inside monitor bounds without displacing the tray anchor
    // away from the cursor unnecessarily.
    let (win_x, win_y) =
        clamp_popup_position((raw_x, raw_y), (menu_w, menu_h), (ax, ay), align, scale);

    let colors = theme.colors();
    let state = Box::new(PopupState {
        items,
        rows,
        scale,
        pad_px,
        colors,
        base_logfont,
        hovered: None,
        pressed: None,
        tracking_leave: false,
        armed: false,
        chosen: None,
        done: false,
    });

    // SAFETY: Standard Win32 DWM-rounded WS_POPUP modal menu window.
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let class_w = wide(POPUP_MENU_CLASS);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            PCWSTR(class_w.as_ptr()),
            PCWSTR::null(),
            WS_POPUP,
            win_x,
            win_y,
            menu_w,
            menu_h,
            Some(owner),
            None,
            Some(hinst.into()),
            None,
        ) else {
            return None;
        };

        // Apply authentic Windows 11 DWM rounded corners (8 DIP), native drop
        // shadow, and 1px hairline border.
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let dark_val = BOOL::from(colors.dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_val as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&colors.border_dwm as *const COLORREF).cast(),
            size_of::<COLORREF>() as u32,
        );

        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);
        (*state_ptr).armed = true;

        // Local modal loop. If WM_QUIT arrives (e.g. installer requesting clean
        // exit while the menu is open), re-post it so the outer app loop exits.
        let mut msg = MSG::default();
        loop {
            if (*state_ptr).done {
                break;
            }
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == 0 {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if ret.0 < 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let state = Box::from_raw(state_ptr);
        let chosen = state.chosen;
        let _ = DestroyWindow(hwnd);
        chosen
    }
}

fn clamp_popup_position(
    raw: (i32, i32),
    size: (i32, i32),
    anchor: (i32, i32),
    align: PopupAlign,
    scale: f32,
) -> (i32, i32) {
    let (raw_x, raw_y) = raw;
    let (w, h) = size;
    let (anchor_x, anchor_y) = anchor;
    let margin = (4.0 * scale).round() as i32;
    // SAFETY: Queries monitor bounds containing the popup anchor point.
    unsafe {
        let hmon = MonitorFromPoint(
            POINT {
                x: anchor_x,
                y: anchor_y,
            },
            MONITOR_DEFAULTTONEAREST,
        );
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return (raw_x, raw_y);
        }
        let bounds = match align {
            PopupAlign::BottomLeft => mi.rcMonitor,
            PopupAlign::TopLeft => mi.rcWork,
        };
        let min_x = bounds.left + margin;
        let max_x = (bounds.right - margin - w).max(min_x);
        let min_y = bounds.top + margin;
        let max_y = (bounds.bottom - margin - h).max(min_y);
        (raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y))
    }
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PopupState };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_ACTIVATE => {
            if state.armed && (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE {
                state.done = true;
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            if state.armed {
                state.done = true;
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_leave {
                state.tracking_leave = true;
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut crc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut crc);
            }
            let next = state.hit_test(x, y, crc.right - crc.left);
            if next != state.hovered {
                state.hovered = next;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            if state.hovered.is_some() || state.pressed.is_some() {
                state.hovered = None;
                state.pressed = None;
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut crc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut crc);
            }
            state.pressed = state.hit_test(x, y, crc.right - crc.left);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let mut crc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut crc);
            }
            let hit = state.hit_test(x, y, crc.right - crc.left);
            let pressed = state.pressed.take();
            if let Some(row_idx) = hit
                && (pressed.is_none() || pressed == Some(row_idx))
            {
                state.activate_row(row_idx);
            } else {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                state.done = true;
            } else if vk == VK_DOWN.0 {
                state.move_selection(1);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            } else if vk == VK_UP.0 {
                state.move_selection(-1);
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            } else if (vk == VK_RETURN.0 || vk == VK_SPACE.0)
                && let Some(row_idx) = state.hovered
            {
                state.activate_row(row_idx);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_popup_menu(hwnd, state);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            state.done = true;
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_popup_menu(hwnd: HWND, state: &PopupState) {
    let mut ps = PAINTSTRUCT::default();
    let mut crc = RECT::default();
    let sc = state.scale;
    let pad = state.pad_px;
    let pill_r = 4.0 * sc; // Concentric with 8 DIP DWM outer corners (`8 - 4 = 4 DIP`)

    // SAFETY: Double-buffered software Surface + ClearType GDI text composite.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let _ = GetClientRect(hwnd, &mut crc);
        let w = (crc.right - crc.left).max(1) as usize;
        let h = (crc.bottom - crc.top).max(1) as usize;

        let mut surface = Surface::new(w, h);
        surface.clear(state.colors.bg);

        for (row_idx, row) in state.rows.iter().enumerate() {
            match &state.items[row.entry_index] {
                PopupEntry::Separator => {
                    let sep_y = (row.top + row.bottom) / 2;
                    surface.fill_rect_opaque(0, sep_y, w as i32, sep_y + 1, state.colors.sep);
                }
                PopupEntry::Item { .. } => {
                    let is_pressed =
                        state.pressed == Some(row_idx) && state.hovered == Some(row_idx);
                    let is_hovered = state.hovered == Some(row_idx);
                    if is_pressed || is_hovered {
                        let fill = if is_pressed {
                            state.colors.press_bg
                        } else {
                            state.colors.hover_bg
                        };
                        surface.fill_rounded_rect(
                            pad as f32,
                            row.top as f32,
                            (w as i32 - pad) as f32,
                            row.bottom as f32,
                            pill_r,
                            fill,
                        );
                    }
                }
            }
        }

        let mem_dc = CreateCompatibleDC(Some(hdc));
        let bmp = CreateCompatibleBitmap(hdc, w as i32, h as i32);
        let old_bmp = SelectObject(mem_dc, HGDIOBJ(bmp.0));

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let _ = SetDIBitsToDevice(
            mem_dc,
            0,
            0,
            w as u32,
            h as u32,
            0,
            0,
            0,
            h as u32,
            surface.bgra.as_ptr().cast(),
            &bmi,
            DIB_RGB_COLORS,
        );

        let _ = SetBkMode(mem_dc, TRANSPARENT);
        let _ = SetTextColor(mem_dc, state.colors.fg);

        let text_left = pad + (28.0 * sc).round() as i32;
        let text_right = w as i32 - pad - (10.0 * sc).round() as i32;

        for row in &state.rows {
            if let PopupEntry::Item {
                label,
                checked,
                font_face,
                ..
            } = &state.items[row.entry_index]
            {
                let item_rc = RECT {
                    left: pad,
                    top: row.top,
                    right: w as i32 - pad,
                    bottom: row.bottom,
                };
                if *checked {
                    draw_native_checkmark(mem_dc, item_rc, sc, state.colors.fg);
                }

                let font = create_font_from_base(&state.base_logfont, font_face);
                let old_f = SelectObject(mem_dc, HGDIOBJ(font.0));
                let mut text_rc = RECT {
                    left: text_left,
                    top: row.top,
                    right: text_right,
                    bottom: row.bottom,
                };
                let mut text_u16: Vec<u16> = label.encode_utf16().collect();
                let _ = DrawTextW(
                    mem_dc,
                    &mut text_u16,
                    &mut text_rc,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
                let _ = SelectObject(mem_dc, old_f);
                let _ = DeleteObject(HGDIOBJ(font.0));
            }
        }

        let _ = BitBlt(hdc, 0, 0, w as i32, h as i32, Some(mem_dc), 0, 0, SRCCOPY);

        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

/// Renders Windows 11's native `Segoe Fluent Icons` (or Win10 `Segoe MDL2
/// Assets`) checkmark glyph `\u{E73E}`, falling back to a crisp GDI polyline.
unsafe fn draw_native_checkmark(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    rc: RECT,
    scale: f32,
    fg: COLORREF,
) {
    let icon_h = -((10.5 * scale).round() as i32);
    let mut glyph_buf = [0xE73Eu16];
    let mut check_rc = RECT {
        left: rc.left + (4.0 * scale).round() as i32,
        top: rc.top,
        right: rc.left + (26.0 * scale).round() as i32,
        bottom: rc.bottom,
    };

    for face in ["Segoe Fluent Icons", "Segoe MDL2 Assets"] {
        let mut lf = LOGFONTW {
            lfHeight: icon_h,
            lfWeight: 400,
            lfCharSet: DEFAULT_CHARSET,
            lfQuality: CLEARTYPE_QUALITY,
            ..Default::default()
        };
        for (dst, ch) in lf.lfFaceName.iter_mut().take(31).zip(face.encode_utf16()) {
            *dst = ch;
        }
        let font = unsafe { CreateFontIndirectW(&lf) };
        if font.is_invalid() {
            continue;
        }
        let old = unsafe { SelectObject(hdc, HGDIOBJ(font.0)) };
        let mut idx = [0xFFFFu16];
        let count = unsafe {
            GetGlyphIndicesW(
                hdc,
                PCWSTR(glyph_buf.as_ptr()),
                1,
                idx.as_mut_ptr(),
                GGI_MARK_NONEXISTING_GLYPHS,
            )
        };
        if count != u32::MAX && idx[0] != 0xFFFF {
            let _ = unsafe {
                DrawTextW(
                    hdc,
                    &mut glyph_buf,
                    &mut check_rc,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                )
            };
            let _ = unsafe { SelectObject(hdc, old) };
            let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
            return;
        }
        let _ = unsafe { SelectObject(hdc, old) };
        let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
    }

    // Fallback GDI vector checkmark if system icon fonts are absent.
    let cx = rc.left + (15.0 * scale).round() as i32;
    let cy = (rc.top + rc.bottom) / 2;
    let stroke = (1.25 * scale).round().max(1.0) as i32;
    let pen = unsafe { CreatePen(PS_SOLID, stroke, fg) };
    let old_pen = unsafe { SelectObject(hdc, HGDIOBJ(pen.0)) };
    let x0 = cx - (3.5 * scale).round() as i32;
    let y0 = cy;
    let x1 = cx - (1.0 * scale).round() as i32;
    let y1 = cy + (2.7 * scale).round() as i32;
    let x2 = cx + (3.8 * scale).round() as i32;
    let y2 = cy - (2.9 * scale).round() as i32;
    let _ = unsafe { MoveToEx(hdc, x0, y0, None) };
    let _ = unsafe { LineTo(hdc, x1, y1) };
    let _ = unsafe { LineTo(hdc, x2, y2) };
    let _ = unsafe { SelectObject(hdc, old_pen) };
    let _ = unsafe { DeleteObject(HGDIOBJ(pen.0)) };
}

fn measure_text_width(hwnd: HWND, text: &str, base: &LOGFONTW, font_face: &str) -> u32 {
    // SAFETY: Measures UTF-16 string extent against the owner window's DC.
    unsafe {
        let hdc = GetDC(Some(hwnd));
        let font = create_font_from_base(base, font_face);
        let old_font = SelectObject(hdc, HGDIOBJ(font.0));
        let text_u16: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &text_u16, &mut sz);
        let _ = SelectObject(hdc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = ReleaseDC(Some(hwnd), hdc);
        sz.cx.max(0) as u32
    }
}

unsafe fn create_font_from_base(base: &LOGFONTW, font_face: &str) -> HFONT {
    let mut lf = *base;
    lf.lfFaceName = [0; 32];
    for (dst, ch) in lf
        .lfFaceName
        .iter_mut()
        .take(31)
        .zip(font_face.encode_utf16())
    {
        *dst = ch;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

#[inline]
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

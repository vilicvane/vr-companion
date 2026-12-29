use crate::{
    canvas::{
        OverlayQrItem, QR_BORDER_PAD_DIP, QrItemAnim, Rgba, Surface, build_selecting_backdrop,
        copy_surface_rect, draw_selecting_items_layered, ease_out_cubic, expand_dirty_cluster,
        hit_test_selecting_items, qr_corner_button_center, render_casting_border_frame,
        render_stop_badge, selecting_item_dirty_bounds, step_smooth,
    },
    display::ScreenRect,
    elevation::wide,
};
use anyhow::{Context, Result, bail};
use std::{
    mem::size_of,
    ptr,
    sync::{
        Once,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
        Graphics::Gdi::{
            AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
            CLEARTYPE_QUALITY, CreateCompatibleDC, CreateDIBSection, CreateFontW, DIB_RGB_COLORS,
            DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
            FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_SEMIBOLD, GetDC, HGDIOBJ,
            ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent},
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW,
                MA_NOACTIVATE, PostMessageW, RegisterClassW, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
                SWP_NOSIZE, SWP_NOZORDER, SetCursor, SetTimer, SetWindowDisplayAffinity,
                SetWindowLongPtrW, SetWindowPos, ShowWindow, ULW_ALPHA, UpdateLayeredWindow,
                WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
                WM_MOUSEMOVE, WM_NCDESTROY, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER,
                WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_EX_TRANSPARENT, WS_POPUP,
            },
        },
    },
    core::PCWSTR,
};

pub const WM_APP_QR_SELECTED: u32 = WM_APP + 20;
pub const WM_APP_OVERLAY_CANCELLED: u32 = WM_APP + 21;
pub const WM_APP_STOP_CAST: u32 = WM_APP + 22;
const WM_MOUSELEAVE: u32 = 0x02A3;

static ALLOW_WINDOW_CAPTURE: AtomicBool = AtomicBool::new(false);

pub fn set_allow_window_capture(allow: bool) {
    ALLOW_WINDOW_CAPTURE.store(allow, Ordering::Relaxed);
}

pub fn allow_window_capture() -> bool {
    ALLOW_WINDOW_CAPTURE.load(Ordering::Relaxed)
}

/// Excludes `hwnd` from screen captures (`WDA_EXCLUDEFROMCAPTURE`) unless
/// `--allow-capture` was explicitly passed for screen-recording demos.
pub(crate) fn apply_capture_exclusion(hwnd: HWND) {
    if !allow_window_capture() {
        // SAFETY: Valid HWND owned by this thread.
        unsafe {
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
    }
}
const TIMER_SELECT_ANIM: usize = 1;
const TIMER_FRAME_ANIM: usize = 1;
const TIMER_BADGE_ANIM: usize = 1;
const TIMER_TOAST_ANIM: usize = 1;
const CAST_FRAME_PERIOD_SECS: f32 = 2.6; // A1 Normal speed
const CAST_FRAME_INTRO_SECS: f32 = 0.26;
const OVERLAY_FADE_IN_SECS: f32 = 0.14;
const TOAST_FADE_IN_SECS: f32 = 0.16;

const SELECTING_CLASS: &str = "VRCompanionSelectingOverlay";
const FRAME_CLASS: &str = "VRCompanionCastFrame";
const BADGE_CLASS: &str = "VRCompanionCastStopBadge";
const TOAST_CLASS: &str = "VRCompanionToast";

static REGISTER_CLASSES: Once = Once::new();

fn ensure_classes_registered() {
    REGISTER_CLASSES.call_once(|| {
        // SAFETY: Registers window classes once for the process lifetime.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();

            let sel_name = wide(SELECTING_CLASS);
            let sel_wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(selecting_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(sel_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&sel_wc);

            let frame_name = wide(FRAME_CLASS);
            let frame_wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(frame_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(frame_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&frame_wc);

            let badge_name = wide(BADGE_CLASS);
            let badge_wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(badge_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(badge_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&badge_wc);

            let toast_name = wide(TOAST_CLASS);
            let toast_wc = WNDCLASSW {
                lpfnWndProc: Some(toast_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PCWSTR(toast_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&toast_wc);
        }
    });
}

struct ToastState {
    started_at: Instant,
}

unsafe extern "system" fn toast_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ToastState };

    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_TOAST_ANIM);
        }
        if !ptr.is_null() {
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    if !ptr.is_null() && msg == WM_TIMER && wparam.0 == TIMER_TOAST_ANIM {
        let state = unsafe { &mut *ptr };
        let t = (state.started_at.elapsed().as_secs_f32() / TOAST_FADE_IN_SECS).clamp(0.0, 1.0);
        let alpha = (ease_out_cubic(t) * 255.0).round() as u8;
        update_layered_constant_alpha(hwnd, alpha);
        if t >= 1.0 {
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_TOAST_ANIM);
            }
        }
        return LRESULT(0);
    }

    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn update_layered_constant_alpha(hwnd: HWND, constant_alpha: u8) {
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: constant_alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: Updates only the hardware DWM constant alpha on an existing layered HWND.
    unsafe {
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            None,
            None,
            None,
            None,
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    }
}

fn present_layered_surface(hwnd: HWND, screen_pos: (i32, i32), surface: &Surface) -> Result<()> {
    present_layered_surface_alpha(hwnd, screen_pos, surface, 255)
}

fn present_layered_surface_alpha(
    hwnd: HWND,
    screen_pos: (i32, i32),
    surface: &Surface,
    constant_alpha: u8,
) -> Result<()> {
    let w = surface.width as i32;
    let h = surface.height as i32;

    // SAFETY: Standard UpdateLayeredWindow presentation from a premultiplied 32-bit DIB.
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            bail!("GetDC(None) failed for layered update");
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            bail!("CreateCompatibleDC failed for layered update");
        }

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

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let dib = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let Ok(dib) = dib else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            bail!("CreateDIBSection failed for layered update");
        };

        ptr::copy_nonoverlapping(surface.bgra.as_ptr(), bits.cast::<u8>(), surface.bgra.len());

        let old = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let dst_pt = POINT {
            x: screen_pos.0,
            y: screen_pos.1,
        };
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: constant_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        let res = UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            Some(&dst_pt),
            Some(&size),
            Some(mem_dc),
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        let _ = SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        res.context("UpdateLayeredWindow failed")?;
    }

    Ok(())
}

struct SelectingState {
    owner: HWND,
    monitor_rect: ScreenRect,
    dpi_scale: f32,
    items: Vec<OverlayQrItem>,
    dirty_bounds: Vec<ScreenRect>,
    anims: Vec<QrItemAnim>,
    backdrop: Surface,
    surface: Surface,
    hovered: Option<usize>,
    pressed: Option<usize>,
    prev_top: Option<usize>,
    pressed_outside: bool,
    notified: bool,
    started_at: Instant,
    appear_done: bool,
    last_tick: Instant,
    anim_timer_active: bool,
}

impl SelectingState {
    fn ensure_anim_timer(&mut self, hwnd: HWND) {
        if !self.anim_timer_active {
            self.last_tick = Instant::now();
            self.anim_timer_active = true;
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_SELECT_ANIM, 16, None);
            }
        }
    }

    fn stop_anim_timer(&mut self, hwnd: HWND) {
        if self.anim_timer_active {
            self.anim_timer_active = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SELECT_ANIM);
            }
        }
    }

    fn current_constant_alpha(&self) -> (u8, bool) {
        let t = (self.started_at.elapsed().as_secs_f32() / OVERLAY_FADE_IN_SECS).clamp(0.0, 1.0);
        let alpha = (ease_out_cubic(t) * 255.0).round() as u8;
        (alpha, t >= 1.0)
    }

    fn redraw_all_initial(&mut self, hwnd: HWND) {
        let all_indices: Vec<usize> = (0..self.items.len()).collect();
        let top_idx = self.pressed.or(self.hovered);
        self.prev_top = top_idx;
        draw_selecting_items_layered(
            &mut self.surface,
            &self.items,
            &self.anims,
            &all_indices,
            top_idx,
            self.dpi_scale,
        );
        let (alpha, done) = self.current_constant_alpha();
        self.appear_done = done;
        let _ = present_layered_surface_alpha(
            hwnd,
            (self.monitor_rect.left, self.monitor_rect.top),
            &self.surface,
            alpha,
        );
    }

    fn tick_animation(&mut self, hwnd: HWND) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;

        let (alpha, appear_done) = self.current_constant_alpha();
        let appear_changed = !self.appear_done;
        self.appear_done = appear_done;

        let mut any_still_moving = !appear_done;
        let mut dirty_seeds = Vec::new();

        for idx in 0..self.items.len() {
            let target_h = if self.hovered == Some(idx) { 1.0 } else { 0.0 };
            let target_p = if self.pressed == Some(idx) { 1.0 } else { 0.0 };
            let prev_h = self.anims[idx].hover_t;
            let prev_p = self.anims[idx].press_t;

            let mh = step_smooth(&mut self.anims[idx].hover_t, target_h, dt, 0.042);
            let mp = step_smooth(&mut self.anims[idx].press_t, target_p, dt, 0.025);
            if mh || mp {
                any_still_moving = true;
            }

            if (self.anims[idx].hover_t - prev_h).abs() > 1e-4
                || (self.anims[idx].press_t - prev_p).abs() > 1e-4
            {
                dirty_seeds.push(idx);
            }
        }

        let top_idx = self.pressed.or(self.hovered);
        if top_idx != self.prev_top {
            if let Some(old) = self.prev_top {
                dirty_seeds.push(old);
            }
            if let Some(new) = top_idx {
                dirty_seeds.push(new);
            }
            self.prev_top = top_idx;
        }

        if !dirty_seeds.is_empty() {
            let cluster = expand_dirty_cluster(&self.dirty_bounds, &dirty_seeds);
            for &idx in &cluster {
                copy_surface_rect(&mut self.surface, &self.backdrop, self.dirty_bounds[idx]);
            }
            draw_selecting_items_layered(
                &mut self.surface,
                &self.items,
                &self.anims,
                &cluster,
                top_idx,
                self.dpi_scale,
            );
            let _ = present_layered_surface_alpha(
                hwnd,
                (self.monitor_rect.left, self.monitor_rect.top),
                &self.surface,
                alpha,
            );
        } else if appear_changed {
            update_layered_constant_alpha(hwnd, alpha);
        }

        if !any_still_moving {
            self.stop_anim_timer(hwnd);
        }
    }

    fn hit_item(&self, x: i32, y: i32) -> Option<usize> {
        hit_test_selecting_items(&self.items, x, y, self.hovered)
    }
}

pub struct SelectingOverlay {
    hwnd: HWND,
}

impl SelectingOverlay {
    pub fn show(owner: HWND, monitor_rect: ScreenRect, qr_rects: &[ScreenRect]) -> Result<Self> {
        ensure_classes_registered();

        let class_name = wide(SELECTING_CLASS);
        // SAFETY: Creates a layered, topmost, NON-ACTIVATING overlay window so
        // transient popups behind it (such as Chrome's QR bubble) never lose focus.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                monitor_rect.left,
                monitor_rect.top,
                monitor_rect.width(),
                monitor_rect.height(),
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .context("create selecting overlay window")?
        };

        // Exclude our overlay from screen captures so subsequent scans never see it.
        apply_capture_exclusion(hwnd);

        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let dpi_scale = dpi as f32 / 96.0;
        let width = monitor_rect.width().max(1) as usize;
        let height = monitor_rect.height().max(1) as usize;
        let items: Vec<OverlayQrItem> = qr_rects
            .iter()
            .map(|&r| OverlayQrItem::from_screen_rect(r, monitor_rect, dpi_scale))
            .collect();
        let dirty_bounds: Vec<ScreenRect> = items
            .iter()
            .map(|item| selecting_item_dirty_bounds(item, width, height, dpi_scale))
            .collect();
        let anims = vec![QrItemAnim::default(); items.len()];
        let backdrop = build_selecting_backdrop(width, height, &items, dpi_scale);
        let surface = Surface {
            width,
            height,
            bgra: backdrop.bgra.clone(),
        };
        let now = Instant::now();

        let mut state = Box::new(SelectingState {
            owner,
            monitor_rect,
            dpi_scale,
            items,
            dirty_bounds,
            anims,
            backdrop,
            surface,
            hovered: None,
            pressed: None,
            prev_top: None,
            pressed_outside: false,
            notified: false,
            started_at: now,
            appear_done: false,
            last_tick: now,
            anim_timer_active: false,
        });
        state.redraw_all_initial(hwnd);
        state.ensure_anim_timer(hwnd);

        let raw = Box::into_raw(state);
        // SAFETY: State is freed in WM_NCDESTROY; show without stealing focus.
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        Ok(Self { hwnd })
    }
}

impl Drop for SelectingOverlay {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            // SAFETY: Destroys our owned overlay HWND; WM_NCDESTROY frees SelectingState.
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_SELECT_ANIM);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

unsafe extern "system" fn selecting_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: GWLP_USERDATA points to our Box<SelectingState> until WM_NCDESTROY.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SelectingState };

    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_SELECT_ANIM);
        }
        if !ptr.is_null() {
            // SAFETY: Reclaims the state allocated in SelectingOverlay::show.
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
        WM_TIMER if wparam.0 == TIMER_SELECT_ANIM => {
            state.tick_animation(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let next_hover = state.hit_item(x, y);
            if next_hover != state.hovered {
                state.hovered = next_hover;
                state.ensure_anim_timer(hwnd);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let cursor_id = if state.hovered.is_some() {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            // SAFETY: Loads a standard system cursor.
            unsafe {
                if let Ok(cur) = LoadCursorW(None, cursor_id) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let hit = state.hit_item(x, y);
            if hit.is_some() {
                state.pressed = hit;
                state.pressed_outside = false;
                state.ensure_anim_timer(hwnd);
            } else {
                state.pressed = None;
                state.pressed_outside = true;
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let pressed = state.pressed.take();
            let pressed_outside = std::mem::take(&mut state.pressed_outside);
            let hit = state.hit_item(x, y);

            if let Some(idx) = pressed
                && hit == Some(idx)
                && !state.notified
            {
                state.notified = true;
                // SAFETY: Posts selected QR index to our own controller window.
                unsafe {
                    let _ = PostMessageW(
                        Some(state.owner),
                        WM_APP_QR_SELECTED,
                        WPARAM(idx),
                        LPARAM(0),
                    );
                }
            } else if pressed_outside && !state.notified {
                state.notified = true;
                unsafe {
                    let _ = PostMessageW(
                        Some(state.owner),
                        WM_APP_OVERLAY_CANCELLED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            } else {
                state.ensure_anim_timer(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => LRESULT(0),
        WM_RBUTTONUP => {
            if !state.notified {
                state.notified = true;
                unsafe {
                    let _ = PostMessageW(
                        Some(state.owner),
                        WM_APP_OVERLAY_CANCELLED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct FrameState {
    qr_rect: ScreenRect,
    cur_pos: (f32, f32),
    target_pos: (f32, f32),
    border_inset: f32,
    dpi_scale: f32,
    started_at: Instant,
    last_tick: Instant,
    surface: Surface,
}

impl FrameState {
    fn compute_layout(qr_rect: ScreenRect, dpi_scale: f32) -> ((i32, i32), usize, usize, f32) {
        let pad = (QR_BORDER_PAD_DIP * dpi_scale).round() as i32;
        let glow_margin = (14.0 * dpi_scale).round() as i32;
        let expand = pad + glow_margin;
        let w = (qr_rect.width() + expand * 2).max(16) as usize;
        let h = (qr_rect.height() + expand * 2).max(16) as usize;
        let pos = (qr_rect.left - expand, qr_rect.top - expand);
        (pos, w, h, glow_margin as f32)
    }

    fn redraw(&mut self, hwnd: HWND) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;

        let _ = step_smooth(&mut self.cur_pos.0, self.target_pos.0, dt, 0.045);
        let _ = step_smooth(&mut self.cur_pos.1, self.target_pos.1, dt, 0.045);

        let elapsed = self.started_at.elapsed().as_secs_f32();
        let phase = (elapsed / CAST_FRAME_PERIOD_SECS).rem_euclid(1.0);
        let intro_t = (elapsed / CAST_FRAME_INTRO_SECS).clamp(0.0, 1.0);
        render_casting_border_frame(
            &mut self.surface,
            self.border_inset,
            phase,
            intro_t,
            self.dpi_scale,
        );
        let _ = present_layered_surface(
            hwnd,
            (self.cur_pos.0.round() as i32, self.cur_pos.1.round() as i32),
            &self.surface,
        );
    }
}

/// Click-through, capture-excluded animated border (A1 Orbiting Comet Sweep)
/// drawn around the actively tracked QR code during casting.
pub struct CastingFrame {
    hwnd: HWND,
}

impl CastingFrame {
    pub fn show(qr_rect: ScreenRect) -> Result<Self> {
        ensure_classes_registered();
        let class_name = wide(FRAME_CLASS);

        // SAFETY: Creates a click-through, non-activating topmost layered window.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TRANSPARENT,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                qr_rect.left,
                qr_rect.top,
                qr_rect.width().max(16),
                qr_rect.height().max(16),
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .context("create casting animated frame")?
        };

        // Exclude from screen captures so the 250ms QR tracker never sees our glow.
        apply_capture_exclusion(hwnd);

        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let dpi_scale = dpi as f32 / 96.0;
        let (pos, w, h, border_inset) = FrameState::compute_layout(qr_rect, dpi_scale);

        let now = Instant::now();
        let mut state = Box::new(FrameState {
            qr_rect,
            cur_pos: (pos.0 as f32, pos.1 as f32),
            target_pos: (pos.0 as f32, pos.1 as f32),
            border_inset,
            dpi_scale,
            started_at: now,
            last_tick: now,
            surface: Surface::new(w, h),
        });
        state.redraw(hwnd);

        let raw = Box::into_raw(state);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(hwnd), TIMER_FRAME_ANIM, 33, None);
        }

        Ok(Self { hwnd })
    }

    pub fn reposition(&self, qr_rect: ScreenRect) {
        if self.hwnd.is_invalid() {
            return;
        }
        // SAFETY: Updates position/size of our own layered window on the UI thread.
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut FrameState;
            if ptr.is_null() {
                return;
            }
            let state = &mut *ptr;
            if state.qr_rect == qr_rect {
                return;
            }
            let (pos, w, h, border_inset) = FrameState::compute_layout(qr_rect, state.dpi_scale);
            let next_target = (pos.0 as f32, pos.1 as f32);
            let jump = (next_target.0 - state.cur_pos.0).hypot(next_target.1 - state.cur_pos.1);
            state.qr_rect = qr_rect;
            state.target_pos = next_target;
            if jump > 420.0 * state.dpi_scale {
                state.cur_pos = next_target;
            }
            state.border_inset = border_inset;
            if state.surface.width != w || state.surface.height != h {
                state.surface = Surface::new(w, h);
                state.redraw(self.hwnd);
            }
        }
    }
}

impl Drop for CastingFrame {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_FRAME_ANIM);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

unsafe extern "system" fn frame_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut FrameState };

    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_FRAME_ANIM);
        }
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
        WM_TIMER if wparam.0 == TIMER_FRAME_ANIM => {
            state.redraw(hwnd);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

struct BadgeState {
    owner: HWND,
    cur_pos: (f32, f32),
    target_pos: (f32, f32),
    size: usize,
    dpi_scale: f32,
    hovered: bool,
    pressed: bool,
    hover_t: f32,
    press_t: f32,
    tracking_leave: bool,
    last_tick: Instant,
    anim_timer_active: bool,
}

impl BadgeState {
    fn ensure_anim_timer(&mut self, hwnd: HWND) {
        if !self.anim_timer_active {
            self.last_tick = Instant::now();
            self.anim_timer_active = true;
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_BADGE_ANIM, 16, None);
            }
        }
    }

    fn stop_anim_timer(&mut self, hwnd: HWND) {
        if self.anim_timer_active {
            self.anim_timer_active = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_BADGE_ANIM);
            }
        }
    }

    fn redraw(&self, hwnd: HWND) {
        let surface = render_stop_badge(self.size, self.hover_t, self.press_t, self.dpi_scale);
        let _ = present_layered_surface(
            hwnd,
            (self.cur_pos.0.round() as i32, self.cur_pos.1.round() as i32),
            &surface,
        );
    }

    fn tick_animation(&mut self, hwnd: HWND) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;

        let target_h = if self.hovered { 1.0 } else { 0.0 };
        let target_p = if self.pressed { 1.0 } else { 0.0 };

        let mh = step_smooth(&mut self.hover_t, target_h, dt, 0.038);
        let mp = step_smooth(&mut self.press_t, target_p, dt, 0.024);
        let mx = step_smooth(&mut self.cur_pos.0, self.target_pos.0, dt, 0.045);
        let my = step_smooth(&mut self.cur_pos.1, self.target_pos.1, dt, 0.045);

        if mh || mp {
            self.redraw(hwnd);
        } else if mx || my {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    self.cur_pos.0.round() as i32,
                    self.cur_pos.1.round() as i32,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        } else {
            self.redraw(hwnd);
        }

        if !mh && !mp && !mx && !my {
            self.stop_anim_timer(hwnd);
        }
    }
}

/// Non-activating floating close badge parked beside the tracked QR code on the
/// VR screen during active casting so the user can cancel with one click.
pub struct CastingBadge {
    hwnd: HWND,
}

impl CastingBadge {
    pub fn show(owner: HWND, qr_rect: ScreenRect, monitor_rect: ScreenRect) -> Result<Self> {
        ensure_classes_registered();
        let class_name = wide(BADGE_CLASS);

        // SAFETY: Creates a small non-activating layered button excluded from capture.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                monitor_rect.left,
                monitor_rect.top,
                40,
                40,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .context("create casting stop badge")?
        };

        apply_capture_exclusion(hwnd);

        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let dpi_scale = dpi as f32 / 96.0;
        let size = (54.0 * dpi_scale).round() as usize;
        let pos = badge_position(qr_rect, monitor_rect, size as i32, dpi_scale);

        let state = Box::new(BadgeState {
            owner,
            cur_pos: (pos.0 as f32, pos.1 as f32),
            target_pos: (pos.0 as f32, pos.1 as f32),
            size,
            dpi_scale,
            hovered: false,
            pressed: false,
            hover_t: 0.0,
            press_t: 0.0,
            tracking_leave: false,
            last_tick: Instant::now(),
            anim_timer_active: false,
        });
        state.redraw(hwnd);

        let raw = Box::into_raw(state);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }

        Ok(Self { hwnd })
    }

    pub fn reposition(&self, qr_rect: ScreenRect, monitor_rect: ScreenRect) {
        if self.hwnd.is_invalid() {
            return;
        }
        // SAFETY: Updates position of our own layered window.
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut BadgeState;
            if ptr.is_null() {
                return;
            }
            let state = &mut *ptr;
            let next_pos =
                badge_position(qr_rect, monitor_rect, state.size as i32, state.dpi_scale);
            let next_target = (next_pos.0 as f32, next_pos.1 as f32);
            if (next_target.0 - state.target_pos.0).abs() > 0.5
                || (next_target.1 - state.target_pos.1).abs() > 0.5
            {
                let jump = (next_target.0 - state.cur_pos.0).hypot(next_target.1 - state.cur_pos.1);
                state.target_pos = next_target;
                if jump > 420.0 * state.dpi_scale {
                    state.cur_pos = next_target;
                    let _ = SetWindowPos(
                        self.hwnd,
                        None,
                        next_pos.0,
                        next_pos.1,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                } else {
                    state.ensure_anim_timer(self.hwnd);
                }
            }
        }
    }
}

impl Drop for CastingBadge {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_BADGE_ANIM);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

fn badge_position(
    qr_rect: ScreenRect,
    monitor_rect: ScreenRect,
    size: i32,
    dpi_scale: f32,
) -> (i32, i32) {
    let (cx, cy) = qr_corner_button_center(qr_rect, monitor_rect, dpi_scale);
    let x = (cx - size as f32 * 0.5).round() as i32;
    let y = (cy - size as f32 * 0.5).round() as i32;
    (x, y)
}

unsafe extern "system" fn badge_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut BadgeState };

    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_BADGE_ANIM);
        }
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
        WM_TIMER if wparam.0 == TIMER_BADGE_ANIM => {
            state.tick_animation(hwnd);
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
            if !state.hovered {
                state.hovered = true;
                state.ensure_anim_timer(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            if state.hovered || state.pressed {
                state.hovered = false;
                state.pressed = false;
                state.ensure_anim_timer(hwnd);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            unsafe {
                if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            state.pressed = true;
            state.ensure_anim_timer(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let was_pressed = std::mem::take(&mut state.pressed);
            if was_pressed {
                unsafe {
                    let _ = PostMessageW(Some(state.owner), WM_APP_STOP_CAST, WPARAM(0), LPARAM(0));
                }
            } else {
                state.ensure_anim_timer(hwnd);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Click-through non-activating toast pill displayed briefly at top-center of
/// the active VR monitor (e.g. when no QR code is detected).
pub struct ToastBanner {
    hwnd: HWND,
}

impl ToastBanner {
    pub fn show(monitor_rect: ScreenRect, message: &str) -> Result<Self> {
        ensure_classes_registered();
        let class_name = wide(TOAST_CLASS);

        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                WS_EX_LAYERED
                    | WS_EX_TOPMOST
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TRANSPARENT,
                PCWSTR(class_name.as_ptr()),
                PCWSTR::null(),
                WS_POPUP,
                monitor_rect.left,
                monitor_rect.top,
                320,
                48,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .context("create toast banner")?
        };

        apply_capture_exclusion(hwnd);

        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        let scale = dpi as f32 / 96.0;
        let w = ((message.chars().count() as f32 * 16.0 + 64.0) * scale)
            .clamp(220.0 * scale, 560.0 * scale)
            .round() as i32;
        let h = (44.0 * scale).round() as i32;
        let x = monitor_rect.left + (monitor_rect.width() - w) / 2;
        let y = monitor_rect.top + (40.0 * scale).round() as i32;

        let mut surface = Surface::new(w as usize, h as usize);
        let r = h as f32 * 0.5;
        surface.fill_rounded_rect(
            1.0,
            1.0,
            w as f32 - 1.0,
            h as f32 - 1.0,
            r,
            Rgba::new(26, 26, 26, 238),
        );
        surface.stroke_rounded_rect(
            1.5,
            1.5,
            w as f32 - 1.5,
            h as f32 - 1.5,
            r - 0.5,
            (1.2 * scale).max(1.0),
            Rgba::new(82, 82, 82, 220),
        );

        present_layered_text_pill(hwnd, (x, y), &mut surface, message, scale, 0)?;

        let state = Box::new(ToastState {
            started_at: Instant::now(),
        });
        let raw = Box::into_raw(state);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(Some(hwnd), TIMER_TOAST_ANIM, 16, None);
        }

        Ok(Self { hwnd })
    }
}

impl Drop for ToastBanner {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_TOAST_ANIM);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

/// Composites crisp Segoe UI text onto a layered pill surface while preserving
/// clean premultiplied alpha for `UpdateLayeredWindow`.
fn present_layered_text_pill(
    hwnd: HWND,
    pos: (i32, i32),
    surface: &mut Surface,
    text: &str,
    scale: f32,
    constant_alpha: u8,
) -> Result<()> {
    let w = surface.width as i32;
    let h = surface.height as i32;

    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));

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

        let mut bits: *mut core::ffi::c_void = ptr::null_mut();
        let dib = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;

        // Draw white text onto a zeroed DIB to capture its luminance mask, then
        // alpha-blend onto our anti-aliased pill surface so GDI's zero alpha byte
        // never punches holes in the layered window.
        let text_len = (w as usize) * (h as usize) * 4;
        ptr::write_bytes(bits.cast::<u8>(), 0, text_len);

        let old_bmp = SelectObject(mem_dc, HGDIOBJ(dib.0));
        let face = wide(crate::i18n::ui_font_name());
        let font = CreateFontW(
            -((15.0 * scale).round() as i32),
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(mem_dc, HGDIOBJ(font.0));
        let _ = SetBkMode(mem_dc, TRANSPARENT);
        let _ = SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));

        let mut rc = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let mut text_u16: Vec<u16> = text.encode_utf16().collect();
        let _ = DrawTextW(
            mem_dc,
            &mut text_u16,
            &mut rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        let _ = SelectObject(mem_dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));

        let text_buf = std::slice::from_raw_parts(bits.cast::<u8>(), text_len);
        for i in (0..text_len).step_by(4) {
            let cov = text_buf[i].max(text_buf[i + 1]).max(text_buf[i + 2]);
            if cov > 0 {
                let sa = cov as f32 / 255.0;
                let inv = 1.0 - sa;
                let dst_b = surface.bgra[i] as f32;
                let dst_g = surface.bgra[i + 1] as f32;
                let dst_r = surface.bgra[i + 2] as f32;
                let dst_a = surface.bgra[i + 3] as f32;
                surface.bgra[i] = (248.0 * sa + dst_b * inv).round().clamp(0.0, 255.0) as u8;
                surface.bgra[i + 1] = (250.0 * sa + dst_g * inv).round().clamp(0.0, 255.0) as u8;
                surface.bgra[i + 2] = (252.0 * sa + dst_r * inv).round().clamp(0.0, 255.0) as u8;
                surface.bgra[i + 3] = (255.0 * sa + dst_a * inv).round().clamp(0.0, 255.0) as u8;
            }
        }

        ptr::copy_nonoverlapping(surface.bgra.as_ptr(), bits.cast::<u8>(), text_len);

        let dst_pt = POINT { x: pos.0, y: pos.1 };
        let size = SIZE { cx: w, cy: h };
        let src_pt = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: constant_alpha,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        let res = UpdateLayeredWindow(
            hwnd,
            Some(screen_dc),
            Some(&dst_pt),
            Some(&size),
            Some(mem_dc),
            Some(&src_pt),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(dib.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        res.context("UpdateLayeredWindow for toast")?;
    }

    Ok(())
}

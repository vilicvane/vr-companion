use crate::{
    canvas::{Rgba, Surface, lerp_f32, lerp_rgba, step_smooth},
    config::{HotkeySpec, LanguageSetting, TrayClickAction},
    display::{ScreenRect, pick_source_monitor},
    elevation::wide,
    i18n::{
        font_for_language_option, language_option_label, tr, tray_click_action_label, ui_font_name,
    },
    popup_menu::{PopupAlign, PopupEntry, PopupTheme, show_popup_menu},
};
use anyhow::{Context, Result};
use std::{mem::size_of, sync::Once, time::Instant};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
                ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
                DIB_RGB_COLORS, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
                DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FONT_CHARSET,
                FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD,
                GetMonitorInfoW, HFONT, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST,
                MONITORINFO, MonitorFromWindow, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode,
                SetDIBitsToDevice, SetTextColor, TRANSPARENT,
            },
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi},
            Input::KeyboardAndMouse::{
                GetKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_CONTROL, VK_ESCAPE,
                VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
            },
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                GWLP_USERDATA, GetClientRect, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect,
                HICON, ICON_BIG, ICON_SMALL, IDC_ARROW, IDC_HAND, IDI_APPLICATION, IMAGE_ICON,
                KillTimer, LR_DEFAULTCOLOR, LR_SHARED, LoadCursorW, LoadImageW, PostMessageW,
                RegisterClassExW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SW_RESTORE,
                SW_SHOW, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW, SetCursor,
                SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowTextW,
                ShowWindow, WM_APP, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND,
                WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCDESTROY, WM_PAINT,
                WM_SETCURSOR, WM_SETICON, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW, WS_CAPTION,
                WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU,
            },
        },
    },
    core::PCWSTR,
};

pub const WM_APP_SETTINGS_CLOSED: u32 = WM_APP + 40;
pub const WM_APP_SETTINGS_TOGGLE_TOUCH: u32 = WM_APP + 41;
pub const WM_APP_SETTINGS_RECORDING: u32 = WM_APP + 42;
pub const WM_APP_SETTINGS_APPLY_HOTKEY: u32 = WM_APP + 43;
pub const WM_APP_SETTINGS_RESET_HOTKEY: u32 = WM_APP + 44;
pub const WM_APP_SETTINGS_TOGGLE_AUTOSTART: u32 = WM_APP + 45;
pub const WM_APP_SETTINGS_RELAUNCH_ADMIN: u32 = WM_APP + 47;
pub const WM_APP_SETTINGS_RESTORE_TOUCH: u32 = WM_APP + 48;
pub const WM_APP_SETTINGS_OPEN_LOGS: u32 = WM_APP + 49;
pub const WM_APP_SETTINGS_SET_LANGUAGE: u32 = WM_APP + 51;
pub const WM_APP_SETTINGS_SET_TRAY_ACTION: u32 = WM_APP + 52;

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_SETTINGS_ANIM: usize = 1;
const SETTINGS_CLASS: &str = "VRCompanionSettingsWindow";
const LOGICAL_WIDTH: i32 = 496;
const LOGICAL_HEIGHT: i32 = 544;

static REGISTER_SETTINGS_CLASS: Once = Once::new();

fn load_embedded_app_icon(cx: i32, cy: i32) -> HICON {
    // SAFETY: Loads the embedded app.ico resource (ID 32512 = IDI_APPLICATION,
    // written by tauri-winres in build.rs) at exact requested pixel size.
    unsafe {
        let Ok(hinst) = GetModuleHandleW(None) else {
            return HICON::default();
        };
        LoadImageW(
            Some(hinst.into()),
            IDI_APPLICATION,
            IMAGE_ICON,
            cx,
            cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

fn apply_window_icons_for_dpi(hwnd: HWND, dpi: u32) {
    // SAFETY: Loads embedded app.ico at exact metrics for `dpi` and applies to hwnd.
    unsafe {
        let big_cx = GetSystemMetricsForDpi(SM_CXICON, dpi).max(32);
        let big_cy = GetSystemMetricsForDpi(SM_CYICON, dpi).max(32);
        let sm_cx = GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16);
        let sm_cy = GetSystemMetricsForDpi(SM_CYSMICON, dpi).max(16);
        let big_icon = load_embedded_app_icon(big_cx, big_cy);
        let sm_icon = load_embedded_app_icon(sm_cx, sm_cy);
        if !big_icon.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big_icon.0 as isize)),
            );
        }
        if !sm_icon.is_invalid() {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(sm_icon.0 as isize)),
            );
        }
    }
}

fn outer_window_size_for_dpi(dpi: u32) -> (i32, i32) {
    let scale = dpi.max(96) as f32 / 96.0;
    let client_w = (LOGICAL_WIDTH as f32 * scale).round() as i32;
    let client_h = (LOGICAL_HEIGHT as f32 * scale).round() as i32;
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    let mut adj = RECT {
        left: 0,
        top: 0,
        right: client_w,
        bottom: client_h,
    };
    // SAFETY: Computes outer frame dimensions for exact client size at `dpi`.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut adj, style, false, Default::default(), dpi.max(96));
    }
    (adj.right - adj.left, adj.bottom - adj.top)
}

fn clamp_to_nearest_work_area(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    // SAFETY: Queries monitor work area for the nearest monitor to `hwnd`.
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return (x, y);
        }
        let work = mi.rcWork;
        let max_x = (work.right - w).max(work.left);
        let max_y = (work.bottom - h).max(work.top);
        (x.clamp(work.left, max_x), y.clamp(work.top, max_y))
    }
}

fn ensure_settings_class_registered() {
    REGISTER_SETTINGS_CLASS.call_once(|| {
        // SAFETY: Registers the settings window class once for the process lifetime.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let name = wide(SETTINGS_CLASS);
            let big_icon =
                load_embedded_app_icon(GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON));
            let small_icon = load_embedded_app_icon(
                GetSystemMetrics(SM_CXSMICON),
                GetSystemMetrics(SM_CYSMICON),
            );
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(settings_wnd_proc),
                hInstance: hinst.into(),
                hIcon: big_icon,
                hIconSm: small_icon,
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchIndicator {
    Active,
    Neutral,
    Warning,
}

#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub language: LanguageSetting,
    pub tray_click_action: TrayClickAction,
    pub autostart_enabled: bool,
    pub hotkey_label: String,
    pub hotkey_registered: bool,
    pub auto_disable_touch: bool,
    pub elevated: bool,
    pub touch_status_label: String,
    pub touch_indicator: TouchIndicator,
    pub notice: Option<(String, bool)>,
}

const CONTROL_COUNT: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlId {
    ToggleAutoTouch,
    RestoreTouch,
    RecordHotkey,
    ResetHotkey,
    TrayActionDropdown,
    ToggleAutostart,
    LanguageDropdown,
    RelaunchAdmin,
    OpenLogs,
}

impl ControlId {
    const ALL: [Self; CONTROL_COUNT] = [
        Self::ToggleAutoTouch,
        Self::RestoreTouch,
        Self::RecordHotkey,
        Self::ResetHotkey,
        Self::TrayActionDropdown,
        Self::ToggleAutostart,
        Self::LanguageDropdown,
        Self::RelaunchAdmin,
        Self::OpenLogs,
    ];

    const fn index(self) -> usize {
        match self {
            Self::ToggleAutoTouch => 0,
            Self::RestoreTouch => 1,
            Self::RecordHotkey => 2,
            Self::ResetHotkey => 3,
            Self::TrayActionDropdown => 4,
            Self::ToggleAutostart => 5,
            Self::LanguageDropdown => 6,
            Self::RelaunchAdmin => 7,
            Self::OpenLogs => 8,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct HitRegion {
    id: ControlId,
    rect: ScreenRect,
}

struct SettingsState {
    owner: HWND,
    dpi_scale: f32,
    snapshot: SettingsSnapshot,
    recording: bool,
    pending_hotkey: Option<HotkeySpec>,
    hovered: Option<ControlId>,
    pressed: Option<ControlId>,
    tracking_leave: bool,
    hit_regions: Vec<HitRegion>,
    tray_dropdown_rect: ScreenRect,
    lang_dropdown_rect: ScreenRect,
    hover_t: [f32; CONTROL_COUNT],
    press_t: [f32; CONTROL_COUNT],
    toggle_t: f32,
    autostart_t: f32,
    record_t: f32,
    last_tick: Instant,
    anim_timer_active: bool,
}

pub struct SettingsWindow {
    hwnd: HWND,
}

impl SettingsWindow {
    pub fn show(owner: HWND, snapshot: SettingsSnapshot) -> Result<Self> {
        ensure_settings_class_registered();

        let monitor = pick_source_monitor();
        let dpi = monitor.as_ref().map(|m| m.dpi).unwrap_or(96).max(96);
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let (win_w, win_h) = outer_window_size_for_dpi(dpi);

        let (x, y) = if let Some(m) = monitor {
            (
                m.rect.left + (m.rect.width() - win_w) / 2,
                m.rect.top + (m.rect.height() - win_h) / 2,
            )
        } else {
            (160, 120)
        };

        let class_name = wide(SETTINGS_CLASS);
        let title = wide(tr().settings_title);

        // SAFETY: Creates our standalone native settings window.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                style,
                x,
                y,
                win_w,
                win_h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .context("create settings window")?
        };

        // Enable native Windows 11 dark titlebar matched to Carbon Gray 100 (#161616)
        // and apply crisp DPI-matched embedded app icons for titlebar + taskbar.
        let dark: i32 = 1;
        let caption_color = COLORREF(0x0016_1616);
        let actual_dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&dark as *const i32).cast(),
                size_of::<i32>() as u32,
            );
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_CAPTION_COLOR,
                (&caption_color as *const COLORREF).cast(),
                size_of::<COLORREF>() as u32,
            );
        }
        apply_window_icons_for_dpi(hwnd, actual_dpi);

        if actual_dpi != dpi {
            let (aw, ah) = outer_window_size_for_dpi(actual_dpi);
            let (cx, cy) = clamp_to_nearest_work_area(hwnd, x, y, aw, ah);
            unsafe {
                let _ = SetWindowPos(hwnd, None, cx, cy, aw, ah, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        let init_toggle = if snapshot.auto_disable_touch {
            1.0
        } else {
            0.0
        };
        let init_autostart = if snapshot.autostart_enabled { 1.0 } else { 0.0 };
        let state = Box::new(SettingsState {
            owner,
            dpi_scale: actual_dpi as f32 / 96.0,
            snapshot,
            recording: false,
            pending_hotkey: None,
            hovered: None,
            pressed: None,
            tracking_leave: false,
            hit_regions: Vec::new(),
            tray_dropdown_rect: ScreenRect::default(),
            lang_dropdown_rect: ScreenRect::default(),
            hover_t: [0.0; CONTROL_COUNT],
            press_t: [0.0; CONTROL_COUNT],
            toggle_t: init_toggle,
            autostart_t: init_autostart,
            record_t: 0.0,
            last_tick: Instant::now(),
            anim_timer_active: false,
        });

        let raw = Box::into_raw(state);
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        // Re-assert icons right after ShowWindow so the Windows 11 taskbar button
        // picks up the live embedded app.ico at the window's active DPI.
        apply_window_icons_for_dpi(hwnd, actual_dpi);

        Ok(Self { hwnd })
    }

    pub fn focus(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_RESTORE);
                let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut SettingsState;
                if !ptr.is_null() {
                    let cur_dpi = GetDpiForWindow(self.hwnd).max(96);
                    (*ptr).apply_dpi_and_bounds(self.hwnd, cur_dpi, None);
                }
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }

    pub fn update(&self, snapshot: SettingsSnapshot) {
        if self.hwnd.is_invalid() {
            return;
        }
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut SettingsState;
            if !ptr.is_null() {
                let state = &mut *ptr;
                state.snapshot = snapshot;
                state.recording = false;
                let title = wide(tr().settings_title);
                let _ = SetWindowTextW(self.hwnd, PCWSTR(title.as_ptr()));
                state.ensure_anim_timer(self.hwnd);
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn take_pending_hotkey(&self) -> Option<HotkeySpec> {
        if self.hwnd.is_invalid() {
            return None;
        }
        unsafe {
            let ptr = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut SettingsState;
            if !ptr.is_null() {
                return (*ptr).pending_hotkey.take();
            }
        }
        None
    }
}

impl Drop for SettingsWindow {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

fn s(val: f32, scale: f32) -> i32 {
    (val * scale).round() as i32
}

fn r(x: i32, y: i32, w: i32, h: i32) -> ScreenRect {
    ScreenRect {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

impl SettingsState {
    fn ensure_anim_timer(&mut self, hwnd: HWND) {
        if !self.anim_timer_active {
            self.last_tick = Instant::now();
            self.anim_timer_active = true;
            unsafe {
                let _ = SetTimer(Some(hwnd), TIMER_SETTINGS_ANIM, 16, None);
            }
        }
    }

    fn stop_anim_timer(&mut self, hwnd: HWND) {
        if self.anim_timer_active {
            self.anim_timer_active = false;
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_SETTINGS_ANIM);
            }
        }
    }

    fn tick_animation(&mut self, hwnd: HWND) {
        let now = Instant::now();
        let dt = (now - self.last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.last_tick = now;

        let mut active = false;

        for id in ControlId::ALL {
            let i = id.index();
            let th = if self.hovered == Some(id) { 1.0 } else { 0.0 };
            let tp = if self.pressed == Some(id) { 1.0 } else { 0.0 };
            active |= step_smooth(&mut self.hover_t[i], th, dt, 0.036);
            active |= step_smooth(&mut self.press_t[i], tp, dt, 0.022);
        }

        let target_toggle = if self.snapshot.auto_disable_touch {
            1.0
        } else {
            0.0
        };
        let target_autostart = if self.snapshot.autostart_enabled {
            1.0
        } else {
            0.0
        };
        let target_record = if self.recording { 1.0 } else { 0.0 };

        active |= step_smooth(&mut self.toggle_t, target_toggle, dt, 0.045);
        active |= step_smooth(&mut self.autostart_t, target_autostart, dt, 0.045);
        active |= step_smooth(&mut self.record_t, target_record, dt, 0.040);

        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }

        if !active {
            self.stop_anim_timer(hwnd);
        }
    }

    fn apply_dpi_and_bounds(&mut self, hwnd: HWND, new_dpi: u32, suggested_rect: Option<RECT>) {
        let dpi = new_dpi.max(96);
        self.dpi_scale = dpi as f32 / 96.0;
        let (win_w, win_h) = outer_window_size_for_dpi(dpi);

        let (raw_x, raw_y) = if let Some(rc) = suggested_rect {
            (rc.left, rc.top)
        } else {
            let mut cur = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut cur);
            }
            (cur.left, cur.top)
        };

        let (x, y) = clamp_to_nearest_work_area(hwnd, raw_x, raw_y, win_w, win_h);
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                x,
                y,
                win_w,
                win_h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            apply_window_icons_for_dpi(hwnd, dpi);
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn set_recording(&mut self, enable: bool, hwnd: HWND) {
        if self.recording == enable {
            return;
        }
        self.recording = enable;
        self.ensure_anim_timer(hwnd);
        unsafe {
            let _ = PostMessageW(
                Some(self.owner),
                WM_APP_SETTINGS_RECORDING,
                WPARAM(usize::from(enable)),
                LPARAM(0),
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<ControlId> {
        self.hit_regions
            .iter()
            .find(|region| region.rect.contains(x, y))
            .map(|region| region.id)
    }

    fn trigger_control(&mut self, id: ControlId, hwnd: HWND) {
        match id {
            ControlId::RecordHotkey => {
                let next = !self.recording;
                self.set_recording(next, hwnd);
            }
            ControlId::ResetHotkey => {
                self.set_recording(false, hwnd);
                unsafe {
                    let _ = PostMessageW(
                        Some(self.owner),
                        WM_APP_SETTINGS_RESET_HOTKEY,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            ControlId::ToggleAutoTouch => {
                self.set_recording(false, hwnd);
                unsafe {
                    let _ = PostMessageW(
                        Some(self.owner),
                        WM_APP_SETTINGS_TOGGLE_TOUCH,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            ControlId::TrayActionDropdown => {
                self.set_recording(false, hwnd);
                self.open_tray_action_menu(hwnd);
            }
            ControlId::ToggleAutostart => {
                self.set_recording(false, hwnd);
                unsafe {
                    let _ = PostMessageW(
                        Some(self.owner),
                        WM_APP_SETTINGS_TOGGLE_AUTOSTART,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            ControlId::LanguageDropdown => {
                self.set_recording(false, hwnd);
                self.open_language_menu(hwnd);
            }
            ControlId::RelaunchAdmin => {
                self.set_recording(false, hwnd);
                unsafe {
                    let _ = PostMessageW(
                        Some(self.owner),
                        WM_APP_SETTINGS_RELAUNCH_ADMIN,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            ControlId::RestoreTouch => {
                self.set_recording(false, hwnd);
                unsafe {
                    let _ = PostMessageW(
                        Some(self.owner),
                        WM_APP_SETTINGS_RESTORE_TOUCH,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            ControlId::OpenLogs => {
                self.set_recording(false, hwnd);
                unsafe {
                    let _ = PostMessageW(
                        Some(self.owner),
                        WM_APP_SETTINGS_OPEN_LOGS,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        }
    }

    fn open_tray_action_menu(&mut self, hwnd: HWND) {
        let mut anchor = POINT {
            x: self.tray_dropdown_rect.left,
            y: self.tray_dropdown_rect.bottom + s(4.0, self.dpi_scale),
        };
        // SAFETY: Maps dropdown client-area bottom-left corner into screen space.
        unsafe {
            let _ = ClientToScreen(hwnd, &mut anchor);
        }

        let font_face = ui_font_name();
        let items: Vec<PopupEntry> = TrayClickAction::ALL
            .iter()
            .map(|&action| PopupEntry::Item {
                id: action.to_code() + 1,
                label: tray_click_action_label(action).into(),
                checked: self.snapshot.tray_click_action == action,
                font_face,
            })
            .collect();

        let dpi = (self.dpi_scale * 96.0).round() as u32;
        if let Some(chosen_id) = show_popup_menu(
            hwnd,
            items,
            (anchor.x, anchor.y),
            PopupAlign::TopLeft,
            dpi,
            PopupTheme::CarbonDark,
            160.0,
        ) {
            let code = chosen_id - 1;
            unsafe {
                let _ = PostMessageW(
                    Some(self.owner),
                    WM_APP_SETTINGS_SET_TRAY_ACTION,
                    WPARAM(code),
                    LPARAM(0),
                );
            }
        }
    }

    fn open_language_menu(&mut self, hwnd: HWND) {
        let mut anchor = POINT {
            x: self.lang_dropdown_rect.left,
            y: self.lang_dropdown_rect.bottom + s(4.0, self.dpi_scale),
        };
        // SAFETY: Maps dropdown client-area bottom-left corner into screen space.
        unsafe {
            let _ = ClientToScreen(hwnd, &mut anchor);
        }

        let items: Vec<PopupEntry> = LanguageSetting::ALL
            .iter()
            .map(|&setting| PopupEntry::Item {
                id: setting.to_code() + 1,
                label: language_option_label(setting).into(),
                checked: self.snapshot.language == setting,
                font_face: font_for_language_option(setting),
            })
            .collect();

        let dpi = (self.dpi_scale * 96.0).round() as u32;
        if let Some(chosen_id) = show_popup_menu(
            hwnd,
            items,
            (anchor.x, anchor.y),
            PopupAlign::TopLeft,
            dpi,
            PopupTheme::CarbonDark,
            160.0,
        ) {
            let code = chosen_id - 1;
            unsafe {
                let _ = PostMessageW(
                    Some(self.owner),
                    WM_APP_SETTINGS_SET_LANGUAGE,
                    WPARAM(code),
                    LPARAM(0),
                );
            }
        }
    }

    fn paint(&mut self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        let mut crc = RECT::default();

        // SAFETY: Standard Win32 double-buffered paint on our settings window.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            let _ = GetClientRect(hwnd, &mut crc);
            let w = (crc.right - crc.left).max(1) as usize;
            let h = (crc.bottom - crc.top).max(1) as usize;
            let sc = self.dpi_scale;

            // Thorough IBM Carbon Gray 100 (`g100`) monochrome dark palette
            // (zero blue anywhere; Accent Green reserved strictly for semantic ON/active states).
            let mut surface = Surface::new(w, h);
            surface.clear(Rgba::new(22, 22, 22, 255)); // #161616 Carbon Gray 100

            self.hit_regions.clear();
            let mut text_ops: Vec<TextOp> = Vec::new();

            let pad = s(16.0, sc);
            let card_w = w as i32 - pad * 2;
            let card_r = 4.0 * sc; // Sharp Carbon geometry
            let card_bg = Rgba::new(38, 38, 38, 255); // #262626 Carbon Gray 90
            let card_border = Rgba::new(57, 57, 57, 255); // #393939 Carbon Gray 80
            let text_primary = rgb(244, 244, 244); // #F4F4F4 Carbon Gray 10
            let text_muted = rgb(168, 168, 168); // #A8A8A8 Carbon Gray 40
            let text_section = rgb(141, 141, 141); // #8D8D8D section overline
            let gap = s(8.0, sc);
            let sec_gap = s(14.0, sc);
            let sec_label_h = s(16.0, sc);
            let sec_label_gap = s(6.0, sc);
            let t = tr();

            // =================================================================
            // Section 1: Touchscreen Guard (Toggle + Live Status + Restore)
            // =================================================================
            let s1_label_y = s(14.0, sc);
            text_ops.push(TextOp::left(
                r(pad + s(2.0, sc), s1_label_y, card_w, sec_label_h),
                t.section_touch.into(),
                FontKind::Section,
                text_section,
            ));

            let c1_y = s1_label_y + sec_label_h + sec_label_gap;
            let c1_row1_h = s(60.0, sc);
            let c1_row2_h = s(46.0, sc);
            let c1_h = c1_row1_h + c1_row2_h;
            draw_card(
                &mut surface,
                pad,
                c1_y,
                card_w,
                c1_h,
                card_r,
                card_bg,
                card_border,
            );

            // Row 1: Auto-disable touch switch
            let sw_w = s(38.0, sc);
            let sw_h = s(20.0, sc);
            let sw_x = pad + card_w - s(16.0, sc) - sw_w;
            let sw_y = c1_y + (c1_row1_h - sw_h) / 2;
            let sw_rc = r(sw_x, sw_y, sw_w, sw_h);
            draw_toggle_switch(
                &mut surface,
                sw_rc,
                self.toggle_t,
                self.hover_t[ControlId::ToggleAutoTouch.index()],
                sc,
            );
            self.hit_regions.push(HitRegion {
                id: ControlId::ToggleAutoTouch,
                rect: r(pad, c1_y, card_w, c1_row1_h),
            });

            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c1_y + s(10.0, sc),
                    sw_x - pad - s(24.0, sc),
                    s(20.0, sc),
                ),
                t.card_touch_title.into(),
                FontKind::Heading,
                text_primary,
            ));
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c1_y + s(32.0, sc),
                    sw_x - pad - s(24.0, sc),
                    s(18.0, sc),
                ),
                t.card_touch_sub.into(),
                FontKind::Sub,
                text_muted,
            ));

            // Hairline divider
            let c1_div_y = c1_y + c1_row1_h;
            surface.fill_rect_opaque(
                pad + s(16.0, sc),
                c1_div_y,
                pad + card_w - s(16.0, sc),
                c1_div_y + 1,
                card_border,
            );

            // Row 2: Live touchscreen status + inline Restore Touch action
            let restore_w = s(96.0, sc);
            let restore_h = s(28.0, sc);
            let restore_x = pad + card_w - s(16.0, sc) - restore_w;
            let restore_y = c1_div_y + (c1_row2_h - restore_h) / 2;
            let restore_rc = r(restore_x, restore_y, restore_w, restore_h);
            draw_button(
                &mut surface,
                restore_rc,
                sc,
                ButtonStyle::Secondary,
                self.hover_t[ControlId::RestoreTouch.index()],
                self.press_t[ControlId::RestoreTouch.index()],
            );
            text_ops.push(TextOp::center(
                restore_rc,
                t.btn_restore_touch.into(),
                FontKind::Body,
                text_primary,
            ));
            self.hit_regions.push(HitRegion {
                id: ControlId::RestoreTouch,
                rect: restore_rc,
            });

            let touch_dot_color = match self.snapshot.touch_indicator {
                TouchIndicator::Active => Rgba::new(66, 190, 101, 255), // Carbon Green 40 (#42BE65)
                TouchIndicator::Warning => Rgba::new(241, 194, 27, 255), // Carbon Yellow 30 (#F1C21B)
                TouchIndicator::Neutral => Rgba::new(141, 141, 141, 255), // Carbon Gray 50 (#8D8D8D)
            };
            surface.fill_circle(
                (pad + s(20.0, sc)) as f32,
                (c1_div_y + c1_row2_h / 2) as f32,
                3.5 * sc,
                touch_dot_color,
            );
            text_ops.push(TextOp::left(
                r(
                    pad + s(32.0, sc),
                    c1_div_y,
                    restore_x - pad - s(40.0, sc),
                    c1_row2_h,
                ),
                self.snapshot.touch_status_label.clone(),
                FontKind::Sub,
                text_muted,
            ));

            // =================================================================
            // Section 2: Code Casting (QR & Mini Program Shortcut)
            // =================================================================
            let s2_label_y = c1_y + c1_h + sec_gap;
            text_ops.push(TextOp::left(
                r(pad + s(2.0, sc), s2_label_y, card_w, sec_label_h),
                t.section_qr.into(),
                FontKind::Section,
                text_section,
            ));

            let c2_y = s2_label_y + sec_label_h + sec_label_gap;
            let c2_h = s(98.0, sc);
            draw_card(
                &mut surface,
                pad,
                c2_y,
                card_w,
                c2_h,
                card_r,
                card_bg,
                card_border,
            );

            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c2_y + s(11.0, sc),
                    card_w - s(32.0, sc),
                    s(20.0, sc),
                ),
                t.card_hotkey_title.into(),
                FontKind::Heading,
                text_primary,
            ));
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c2_y + s(32.0, sc),
                    card_w - s(32.0, sc),
                    s(18.0, sc),
                ),
                t.card_hotkey_sub.into(),
                FontKind::Sub,
                text_muted,
            ));

            let btn_y = c2_y + s(56.0, sc);
            let btn_h = s(30.0, sc);
            let reset_w = s(76.0, sc);
            let edit_w = s(88.0, sc);
            let reset_x = pad + card_w - s(16.0, sc) - reset_w;
            let edit_x = reset_x - gap - edit_w;
            let pill_x = pad + s(16.0, sc);
            let pill_w = (edit_x - gap - pill_x).max(s(120.0, sc));
            let pill_rc = r(pill_x, btn_y, pill_w, btn_h);

            let idle_pill_border = if self.snapshot.hotkey_registered {
                Rgba::new(82, 82, 82, 255) // #525252 Carbon Gray 70
            } else {
                Rgba::new(241, 194, 27, 255) // Carbon Yellow 30
            };
            let pill_bg = lerp_rgba(
                Rgba::new(22, 22, 22, 255), // #161616 Carbon Gray 100
                Rgba::new(25, 36, 29, 255), // subtle dark Carbon Green tint while recording
                self.record_t,
            );
            let pill_border = lerp_rgba(
                idle_pill_border,
                Rgba::new(66, 190, 101, 255), // Carbon Green 40 focus border
                self.record_t,
            );
            let pill_text = if self.recording {
                t.hotkey_recording_hint.into()
            } else {
                self.snapshot.hotkey_label.clone()
            };
            let pill_fg = colorref_lerp(
                Rgba::new(244, 244, 244, 255),
                Rgba::new(167, 240, 186, 255), // Carbon Green 20
                self.record_t,
            );
            draw_card(
                &mut surface,
                pill_rc.left,
                pill_rc.top,
                pill_rc.width(),
                pill_rc.height(),
                4.0 * sc,
                pill_bg,
                pill_border,
            );
            text_ops.push(TextOp::center(
                pill_rc,
                pill_text,
                FontKind::BodyMedium,
                pill_fg,
            ));

            let edit_rc = r(edit_x, btn_y, edit_w, btn_h);
            draw_button(
                &mut surface,
                edit_rc,
                sc,
                ButtonStyle::Secondary,
                self.hover_t[ControlId::RecordHotkey.index()],
                self.press_t[ControlId::RecordHotkey.index()],
            );
            text_ops.push(TextOp::center(
                edit_rc,
                if self.recording {
                    t.btn_cancel_recording.into()
                } else {
                    t.btn_change_hotkey.into()
                },
                FontKind::BodyMedium,
                text_primary,
            ));
            self.hit_regions.push(HitRegion {
                id: ControlId::RecordHotkey,
                rect: edit_rc,
            });

            let reset_rc = r(reset_x, btn_y, reset_w, btn_h);
            draw_button(
                &mut surface,
                reset_rc,
                sc,
                ButtonStyle::Secondary,
                self.hover_t[ControlId::ResetHotkey.index()],
                self.press_t[ControlId::ResetHotkey.index()],
            );
            text_ops.push(TextOp::center(
                reset_rc,
                t.btn_reset_default.into(),
                FontKind::Body,
                text_primary,
            ));
            self.hit_regions.push(HitRegion {
                id: ControlId::ResetHotkey,
                rect: reset_rc,
            });

            // =================================================================
            // Section 3: General (Tray Click + Autostart + Language + Status)
            // =================================================================
            let s3_label_y = c2_y + c2_h + sec_gap;
            text_ops.push(TextOp::left(
                r(pad + s(2.0, sc), s3_label_y, card_w, sec_label_h),
                t.section_general.into(),
                FontKind::Section,
                text_section,
            ));

            let c3_y = s3_label_y + sec_label_h + sec_label_gap;
            let c3_row1_h = s(56.0, sc);
            let c3_row2_h = s(56.0, sc);
            let c3_row3_h = s(56.0, sc);
            let c3_row4_h = s(48.0, sc);
            let c3_h = c3_row1_h + c3_row2_h + c3_row3_h + c3_row4_h;
            draw_card(
                &mut surface,
                pad,
                c3_y,
                card_w,
                c3_h,
                card_r,
                card_bg,
                card_border,
            );

            // Row 1: Tray icon left-click default action dropdown
            let dd_w = s(160.0, sc);
            let dd_h = s(30.0, sc);
            let dd_x = pad + card_w - s(16.0, sc) - dd_w;
            let tray_dd_y = c3_y + (c3_row1_h - dd_h) / 2;
            let tray_dd_rc = r(dd_x, tray_dd_y, dd_w, dd_h);
            self.tray_dropdown_rect = tray_dd_rc;
            draw_dropdown(
                &mut surface,
                tray_dd_rc,
                sc,
                self.hover_t[ControlId::TrayActionDropdown.index()],
                self.press_t[ControlId::TrayActionDropdown.index()],
            );
            text_ops.push(TextOp::left(
                r(
                    tray_dd_rc.left + s(11.0, sc),
                    tray_dd_rc.top,
                    tray_dd_rc.width() - s(32.0, sc),
                    tray_dd_rc.height(),
                ),
                tray_click_action_label(self.snapshot.tray_click_action).into(),
                FontKind::Body,
                text_primary,
            ));
            self.hit_regions.push(HitRegion {
                id: ControlId::TrayActionDropdown,
                rect: tray_dd_rc,
            });
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c3_y + s(9.0, sc),
                    dd_x - pad - s(24.0, sc),
                    s(20.0, sc),
                ),
                t.card_tray_click_title.into(),
                FontKind::Heading,
                text_primary,
            ));
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c3_y + s(30.0, sc),
                    dd_x - pad - s(24.0, sc),
                    s(18.0, sc),
                ),
                t.card_tray_click_sub.into(),
                FontKind::Sub,
                text_muted,
            ));

            // Divider 1->2
            let c3_div1_y = c3_y + c3_row1_h;
            surface.fill_rect_opaque(
                pad + s(16.0, sc),
                c3_div1_y,
                pad + card_w - s(16.0, sc),
                c3_div1_y + 1,
                card_border,
            );

            // Row 2: Start at sign-in toggle
            let auto_sw_y = c3_div1_y + (c3_row2_h - sw_h) / 2;
            let auto_sw_rc = r(sw_x, auto_sw_y, sw_w, sw_h);
            draw_toggle_switch(
                &mut surface,
                auto_sw_rc,
                self.autostart_t,
                self.hover_t[ControlId::ToggleAutostart.index()],
                sc,
            );
            self.hit_regions.push(HitRegion {
                id: ControlId::ToggleAutostart,
                rect: r(pad, c3_div1_y, card_w, c3_row2_h),
            });
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c3_div1_y + s(9.0, sc),
                    sw_x - pad - s(24.0, sc),
                    s(20.0, sc),
                ),
                t.card_autostart_title.into(),
                FontKind::Heading,
                text_primary,
            ));
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c3_div1_y + s(30.0, sc),
                    sw_x - pad - s(24.0, sc),
                    s(18.0, sc),
                ),
                t.card_autostart_sub.into(),
                FontKind::Sub,
                text_muted,
            ));

            // Divider 2->3
            let c3_div2_y = c3_div1_y + c3_row2_h;
            surface.fill_rect_opaque(
                pad + s(16.0, sc),
                c3_div2_y,
                pad + card_w - s(16.0, sc),
                c3_div2_y + 1,
                card_border,
            );

            // Row 3: Language dropdown
            let lang_dd_y = c3_div2_y + (c3_row3_h - dd_h) / 2;
            let lang_dd_rc = r(dd_x, lang_dd_y, dd_w, dd_h);
            self.lang_dropdown_rect = lang_dd_rc;
            draw_dropdown(
                &mut surface,
                lang_dd_rc,
                sc,
                self.hover_t[ControlId::LanguageDropdown.index()],
                self.press_t[ControlId::LanguageDropdown.index()],
            );
            text_ops.push(TextOp::left(
                r(
                    lang_dd_rc.left + s(11.0, sc),
                    lang_dd_rc.top,
                    lang_dd_rc.width() - s(32.0, sc),
                    lang_dd_rc.height(),
                ),
                language_option_label(self.snapshot.language).into(),
                FontKind::LanguageLabel,
                text_primary,
            ));
            self.hit_regions.push(HitRegion {
                id: ControlId::LanguageDropdown,
                rect: lang_dd_rc,
            });
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c3_div2_y + s(9.0, sc),
                    dd_x - pad - s(24.0, sc),
                    s(20.0, sc),
                ),
                t.card_language_title.into(),
                FontKind::Heading,
                text_primary,
            ));
            text_ops.push(TextOp::left(
                r(
                    pad + s(16.0, sc),
                    c3_div2_y + s(30.0, sc),
                    dd_x - pad - s(24.0, sc),
                    s(18.0, sc),
                ),
                t.card_language_sub.into(),
                FontKind::Sub,
                text_muted,
            ));

            // Divider 3->4
            let c3_div3_y = c3_div2_y + c3_row3_h;
            surface.fill_rect_opaque(
                pad + s(16.0, sc),
                c3_div3_y,
                pad + card_w - s(16.0, sc),
                c3_div3_y + 1,
                card_border,
            );

            // Row 4: Privilege status (or inline feedback notice) + right-aligned actions
            let needs_admin = self.snapshot.auto_disable_touch && !self.snapshot.elevated;
            let perm_dot_color = if let Some((_, is_error)) = &self.snapshot.notice {
                if *is_error {
                    Rgba::new(250, 77, 86, 255) // Carbon Red 50 (#FA4D56)
                } else {
                    Rgba::new(66, 190, 101, 255) // Carbon Green 40 (#42BE65)
                }
            } else if needs_admin {
                Rgba::new(241, 194, 27, 255) // Carbon Yellow 30 (#F1C21B)
            } else if self.snapshot.elevated {
                Rgba::new(66, 190, 101, 255) // Carbon Green 40 (#42BE65)
            } else {
                Rgba::new(141, 141, 141, 255) // Carbon Gray 50 (#8D8D8D)
            };
            let perm_cy = c3_div3_y + c3_row4_h / 2;
            surface.fill_circle(
                (pad + s(20.0, sc)) as f32,
                perm_cy as f32,
                3.5 * sc,
                perm_dot_color,
            );

            let act_h = s(28.0, sc);
            let act_y = c3_div3_y + (c3_row4_h - act_h) / 2;
            let logs_w = s(92.0, sc);
            let logs_x = pad + card_w - s(16.0, sc) - logs_w;
            let logs_rc = r(logs_x, act_y, logs_w, act_h);
            draw_button(
                &mut surface,
                logs_rc,
                sc,
                ButtonStyle::Secondary,
                self.hover_t[ControlId::OpenLogs.index()],
                self.press_t[ControlId::OpenLogs.index()],
            );
            text_ops.push(TextOp::center(
                logs_rc,
                t.btn_open_logs.into(),
                FontKind::Body,
                text_primary,
            ));
            self.hit_regions.push(HitRegion {
                id: ControlId::OpenLogs,
                rect: logs_rc,
            });

            let mut status_right = logs_x - s(10.0, sc);
            if needs_admin {
                let bw = s(134.0, sc);
                let bx = logs_x - gap - bw;
                let rc = r(bx, act_y, bw, act_h);
                draw_button(
                    &mut surface,
                    rc,
                    sc,
                    ButtonStyle::Primary,
                    self.hover_t[ControlId::RelaunchAdmin.index()],
                    self.press_t[ControlId::RelaunchAdmin.index()],
                );
                text_ops.push(TextOp::center(
                    rc,
                    t.btn_relaunch_admin.into(),
                    FontKind::BodyMedium,
                    rgb(22, 22, 22),
                ));
                self.hit_regions.push(HitRegion {
                    id: ControlId::RelaunchAdmin,
                    rect: rc,
                });
                status_right = bx - s(10.0, sc);
            }

            let (status_text, status_color) = if let Some((msg, is_error)) = &self.snapshot.notice {
                (
                    msg.clone(),
                    if *is_error {
                        rgb(255, 131, 137) // Carbon Red 40
                    } else {
                        rgb(66, 190, 101) // Carbon Green 40
                    },
                )
            } else {
                let perm_line = if self.snapshot.elevated {
                    t.perm_admin
                } else {
                    t.perm_standard
                };
                (perm_line.into(), text_muted)
            };
            text_ops.push(TextOp::left(
                r(
                    pad + s(32.0, sc),
                    c3_div3_y,
                    (status_right - pad - s(32.0, sc)).max(s(80.0, sc)),
                    c3_row4_h,
                ),
                status_text,
                FontKind::Sub,
                status_color,
            ));

            // Double-buffered composite: blit Surface + ClearType GDI text, then single BitBlt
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

            let ui_face = ui_font_name();
            let lang_face = font_for_language_option(self.snapshot.language);
            let f_section = make_font(ui_face, s(11.0, sc), FW_SEMIBOLD.0 as i32);
            let f_heading = make_font(ui_face, s(14.0, sc), FW_SEMIBOLD.0 as i32);
            let f_body = make_font(ui_face, s(13.0, sc), FW_NORMAL.0 as i32);
            let f_body_med = make_font(ui_face, s(13.0, sc), FW_MEDIUM.0 as i32);
            let f_sub = make_font(ui_face, s(12.0, sc), FW_NORMAL.0 as i32);
            let f_lang = make_font(lang_face, s(13.0, sc), FW_NORMAL.0 as i32);

            let _ = SetBkMode(mem_dc, TRANSPARENT);
            for op in text_ops {
                let font = match op.font {
                    FontKind::Section => f_section,
                    FontKind::Heading => f_heading,
                    FontKind::Body => f_body,
                    FontKind::BodyMedium => f_body_med,
                    FontKind::Sub => f_sub,
                    FontKind::LanguageLabel => f_lang,
                };
                let old_f = SelectObject(mem_dc, HGDIOBJ(font.0));
                let _ = SetTextColor(mem_dc, op.color);
                let mut rc = op.rect.to_win32();
                let mut text_u16: Vec<u16> = op.text.encode_utf16().collect();
                let flags = match op.align {
                    TextAlign::Left => {
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX
                    }
                    TextAlign::Center => {
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX
                    }
                };
                let _ = DrawTextW(mem_dc, &mut text_u16, &mut rc, flags);
                let _ = SelectObject(mem_dc, old_f);
            }

            let _ = BitBlt(hdc, 0, 0, w as i32, h as i32, Some(mem_dc), 0, 0, SRCCOPY);

            let _ = DeleteObject(HGDIOBJ(f_section.0));
            let _ = DeleteObject(HGDIOBJ(f_heading.0));
            let _ = DeleteObject(HGDIOBJ(f_body.0));
            let _ = DeleteObject(HGDIOBJ(f_body_med.0));
            let _ = DeleteObject(HGDIOBJ(f_sub.0));
            let _ = DeleteObject(HGDIOBJ(f_lang.0));
            let _ = SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem_dc);
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

#[derive(Clone, Copy)]
enum FontKind {
    Section,
    Heading,
    Body,
    BodyMedium,
    Sub,
    LanguageLabel,
}

#[derive(Clone, Copy)]
enum TextAlign {
    Left,
    Center,
}

struct TextOp {
    rect: ScreenRect,
    text: String,
    font: FontKind,
    color: COLORREF,
    align: TextAlign,
}

impl TextOp {
    fn left(rect: ScreenRect, text: String, font: FontKind, color: COLORREF) -> Self {
        Self {
            rect,
            text,
            font,
            color,
            align: TextAlign::Left,
        }
    }

    fn center(rect: ScreenRect, text: String, font: FontKind, color: COLORREF) -> Self {
        Self {
            rect,
            text,
            font,
            color,
            align: TextAlign::Center,
        }
    }
}

#[derive(Clone, Copy)]
enum ButtonStyle {
    Primary,
    Secondary,
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16))
}

fn colorref_lerp(a: Rgba, b: Rgba, t: f32) -> COLORREF {
    let c = lerp_rgba(a, b, t);
    rgb(c.r, c.g, c.b)
}

unsafe fn make_font(face_name: &str, px: i32, weight: i32) -> HFONT {
    let face = wide(face_name);
    unsafe {
        CreateFontW(
            -px,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_card(
    surface: &mut Surface,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    radius: f32,
    bg: Rgba,
    border: Rgba,
) {
    surface.fill_rounded_rect(
        x as f32,
        y as f32,
        (x + w) as f32,
        (y + h) as f32,
        radius,
        bg,
    );
    surface.stroke_rounded_rect(
        x as f32 + 0.5,
        y as f32 + 0.5,
        (x + w) as f32 - 0.5,
        (y + h) as f32 - 0.5,
        radius,
        1.0,
        border,
    );
}

fn draw_dropdown(surface: &mut Surface, rc: ScreenRect, scale: f32, hover_t: f32, press_t: f32) {
    let bg = lerp_rgba(
        lerp_rgba(
            Rgba::new(22, 22, 22, 255),
            Rgba::new(43, 43, 43, 255),
            hover_t,
        ),
        Rgba::new(30, 30, 30, 255),
        press_t,
    );
    let border = lerp_rgba(
        Rgba::new(82, 82, 82, 255),
        Rgba::new(141, 141, 141, 255),
        hover_t.max(press_t),
    );
    draw_card(
        surface,
        rc.left,
        rc.top,
        rc.width(),
        rc.height(),
        4.0 * scale,
        bg,
        border,
    );

    let chev_cx = (rc.right - s(13.0, scale)) as f32;
    let chev_cy = (rc.top + rc.bottom) as f32 * 0.5 + 0.5 * scale;
    let chev_col = lerp_rgba(
        Rgba::new(198, 198, 198, 255),
        Rgba::new(244, 244, 244, 255),
        hover_t,
    );
    let chev_arm = 3.5 * scale;
    let chev_stroke = (1.35 * scale).max(1.2);
    surface.draw_segment(
        chev_cx - chev_arm,
        chev_cy - chev_arm * 0.55,
        chev_cx,
        chev_cy + chev_arm * 0.55,
        chev_stroke,
        chev_col,
    );
    surface.draw_segment(
        chev_cx,
        chev_cy + chev_arm * 0.55,
        chev_cx + chev_arm,
        chev_cy - chev_arm * 0.55,
        chev_stroke,
        chev_col,
    );
}

fn draw_button(
    surface: &mut Surface,
    rc: ScreenRect,
    scale: f32,
    style: ButtonStyle,
    hover_t: f32,
    press_t: f32,
) {
    let (bg, border) = match style {
        ButtonStyle::Primary => {
            // High-contrast Carbon monochrome primary CTA (zero blue)
            let h = lerp_rgba(
                Rgba::new(244, 244, 244, 255), // #F4F4F4 Carbon Gray 10
                Rgba::new(224, 224, 224, 255), // #E0E0E0 Carbon Gray 20
                hover_t,
            );
            let fill = lerp_rgba(h, Rgba::new(198, 198, 198, 255), press_t);
            (fill, Rgba::new(244, 244, 244, 255))
        }
        ButtonStyle::Secondary => {
            let h = lerp_rgba(
                Rgba::new(57, 57, 57, 255), // #393939 Carbon Gray 80
                Rgba::new(76, 76, 76, 255), // #4C4C4C Carbon Gray 70 hover
                hover_t,
            );
            let fill = lerp_rgba(h, Rgba::new(45, 45, 45, 255), press_t);
            let b = lerp_rgba(
                Rgba::new(82, 82, 82, 255),
                Rgba::new(111, 111, 111, 255),
                hover_t,
            );
            (fill, b)
        }
    };
    draw_card(
        surface,
        rc.left,
        rc.top,
        rc.width(),
        rc.height(),
        4.0 * scale,
        bg,
        border,
    );
}

fn draw_toggle_switch(surface: &mut Surface, rc: ScreenRect, on_t: f32, hover_t: f32, scale: f32) {
    let radius = rc.height() as f32 * 0.5;
    let off_col = lerp_rgba(
        Rgba::new(82, 82, 82, 255),    // #525252 Carbon Gray 70
        Rgba::new(111, 111, 111, 255), // #6F6F6F Carbon Gray 60
        hover_t,
    );
    let on_col = lerp_rgba(
        Rgba::new(36, 161, 72, 255), // #24A148 Carbon Green 50
        Rgba::new(43, 182, 86, 255), // balanced lighter green hover
        hover_t,
    );
    let track = lerp_rgba(off_col, on_col, on_t);

    surface.fill_rounded_rect(
        rc.left as f32,
        rc.top as f32,
        rc.right as f32,
        rc.bottom as f32,
        radius,
        track,
    );

    let thumb_r = radius - 3.0 * scale;
    let cy = rc.top as f32 + radius;
    let cx = lerp_f32(rc.left as f32 + radius, rc.right as f32 - radius, on_t);
    surface.fill_circle(cx, cy, thumb_r.max(4.0), Rgba::new(244, 244, 244, 255));
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsState };

    if msg == WM_NCDESTROY {
        unsafe {
            let _ = KillTimer(Some(hwnd), TIMER_SETTINGS_ANIM);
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
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wparam.0 == TIMER_SETTINGS_ANIM => {
            state.tick_animation(hwnd);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as u32;
            let suggested = if lparam.0 != 0 {
                Some(unsafe { *(lparam.0 as *const RECT) })
            } else {
                None
            };
            state.apply_dpi_and_bounds(hwnd, new_dpi, suggested);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            let cur_dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            state.apply_dpi_and_bounds(hwnd, cur_dpi, None);
            LRESULT(0)
        }
        WM_PAINT => {
            state.paint(hwnd);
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
            let next = state.hit_test(x, y);
            if next != state.hovered {
                state.hovered = next;
                state.ensure_anim_timer(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_leave = false;
            if state.hovered.is_some() || state.pressed.is_some() {
                state.hovered = None;
                state.pressed = None;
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
            state.pressed = state.hit_test(x, y);
            state.ensure_anim_timer(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let pressed = state.pressed.take();
            let hit = state.hit_test(x, y);
            if let Some(id) = pressed
                && hit == Some(id)
            {
                state.trigger_control(id, hwnd);
            }
            state.ensure_anim_timer(hwnd);
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u32;
            if vk == u32::from(VK_ESCAPE.0) {
                if state.recording {
                    state.set_recording(false, hwnd);
                } else {
                    unsafe {
                        let _ = PostMessageW(
                            Some(state.owner),
                            WM_APP_SETTINGS_CLOSED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                return LRESULT(0);
            }

            if state.recording {
                // Ignore bare modifier presses until a primary key is pressed.
                if matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
                    return LRESULT(0);
                }
                let ctrl = unsafe { GetKeyState(i32::from(VK_CONTROL.0)) } < 0;
                let alt = unsafe { GetKeyState(i32::from(VK_MENU.0)) } < 0;
                let shift = unsafe { GetKeyState(i32::from(VK_SHIFT.0)) } < 0;
                let win = unsafe { GetKeyState(i32::from(VK_LWIN.0)) } < 0
                    || unsafe { GetKeyState(i32::from(VK_RWIN.0)) } < 0;

                if let Some(spec) = HotkeySpec::from_recorded(ctrl, alt, shift, win, vk) {
                    state.pending_hotkey = Some(spec);
                    state.set_recording(false, hwnd);
                    unsafe {
                        let _ = PostMessageW(
                            Some(state.owner),
                            WM_APP_SETTINGS_APPLY_HOTKEY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                } else {
                    state.snapshot.notice = Some((tr().notice_record_modifier_hint.into(), true));
                    unsafe {
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
                return LRESULT(0);
            }

            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_CLOSE => {
            state.set_recording(false, hwnd);
            unsafe {
                let _ = PostMessageW(
                    Some(state.owner),
                    WM_APP_SETTINGS_CLOSED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

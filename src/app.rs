use crate::{
    canvas::create_tray_icon,
    capture::capture_rect_gray,
    cast_window::CastWindow,
    config::{AppConfig, HotkeySpec, LanguageSetting, load_config, save_config},
    display::{
        CastTarget, ScreenRect, TemporaryInternalDisplay, enumerate_monitors, pick_source_monitor,
        prepare_internal_display_for_cast, query_display_summary,
    },
    elevation::{
        confirm_uninstall_dialog, install_dir, is_elevated, is_fully_installed,
        is_running_from_install_dir, launch_self_elevated, open_folder,
        perform_self_install_and_launch, perform_uninstall, wide,
    },
    i18n::{set_active_language, tr},
    log_error, log_info, log_warn,
    logging::data_dir,
    overlay::{
        CastingBadge, CastingFrame, SelectingOverlay, ToastBanner, WM_APP_OVERLAY_CANCELLED,
        WM_APP_QR_SELECTED, WM_APP_STOP_CAST, allow_window_capture,
    },
    qr::{DetectedQr, TrackHint, detect_qr_codes, detect_qr_codes_for_tracking},
    settings_window::{
        SettingsSnapshot, SettingsWindow, WM_APP_SETTINGS_APPLY_HOTKEY, WM_APP_SETTINGS_CLOSED,
        WM_APP_SETTINGS_INSTALL_AUTOSTART, WM_APP_SETTINGS_OPEN_LOGS, WM_APP_SETTINGS_RECORDING,
        WM_APP_SETTINGS_RELAUNCH_ADMIN, WM_APP_SETTINGS_RESET_HOTKEY,
        WM_APP_SETTINGS_RESTORE_TOUCH, WM_APP_SETTINGS_SET_LANGUAGE, WM_APP_SETTINGS_TOGGLE_TOUCH,
        WM_APP_SETTINGS_UNINSTALL_AUTOSTART,
    },
    touch::TouchController,
};
use anyhow::{Context, Result};
use std::{
    collections::HashMap,
    mem::size_of,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW},
            Power::{
                HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
            },
            Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
            SystemServices::{GUID_CONSOLE_DISPLAY_STATE, GUID_MONITOR_POWER_ON},
        },
        UI::{
            HiDpi::GetSystemMetricsForDpi,
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey,
                UnregisterHotKey, VK_ESCAPE, VK_LBUTTON,
            },
            Shell::{
                NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
                Shell_NotifyIconW,
            },
            WindowsAndMessaging::{
                AppendMenuW, ChangeWindowMessageFilterEx, ClipCursor, CreatePopupMenu,
                CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow,
                DispatchMessageW, EnumWindows, GW_OWNER, GWL_EXSTYLE, GWLP_USERDATA, GetCursorPos,
                GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId,
                HICON, IsIconic, IsWindow, IsWindowVisible, IsZoomed, KillTimer, MF_CHECKED,
                MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MSGFLT_ALLOW, PostMessageW,
                PostQuitMessage, REGISTER_NOTIFICATION_FLAGS, RegisterClassW,
                RegisterWindowMessageW, SM_CXSMICON, SW_MAXIMIZE, SW_SHOWNOACTIVATE,
                SWP_NOACTIVATE, SWP_NOZORDER, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
                SetWindowPos, ShowWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON,
                TPM_WORKAREA, TrackPopupMenuEx, TranslateMessage, WM_APP, WM_CLOSE, WM_COMMAND,
                WM_DESTROY, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENDSESSION,
                WM_HOTKEY, WM_LBUTTONUP, WM_NCDESTROY, WM_NULL, WM_POWERBROADCAST,
                WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
                WS_EX_TOOLWINDOW, WS_OVERLAPPED,
            },
        },
    },
    core::{BOOL, PCSTR, PCWSTR},
};

pub const CONTROLLER_CLASS: &str = "VRCompanionControllerWindow";
pub const WM_APP_OPEN_SETTINGS: u32 = WM_APP + 50;

const WM_APP_TRAY: u32 = WM_APP + 1;
const HOTKEY_ID: i32 = 1;
const HOTKEY_ESC_ID: i32 = 2;
const TRAY_UID: u32 = 1;

const TIMER_TOUCH_DEBOUNCE: usize = 1;
const TIMER_QR_SYNC: usize = 2;
const TIMER_TOAST_HIDE: usize = 3;
const TIMER_WINDOW_POS_RESTORE: usize = 4;

const CMD_SCAN_OR_STOP: usize = 1001;
const CMD_TOGGLE_AUTO_TOUCH: usize = 1002;
const CMD_OPEN_SETTINGS: usize = 1003;
const CMD_EXIT: usize = 1004;

/// High-frequency burst polling interval (~30 FPS) automatically engaged
/// whenever the tracked QR updates rapidly (e.g. animated BC-UR / fountain-code
/// data transfer), dropping back to the idle poll interval after quiet time.
const QR_BURST_POLL_MS: u32 = 33;
const QR_BURST_HOLD: Duration = Duration::from_millis(1500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowSnap {
    rect: ScreenRect,
    maximized: bool,
}

struct PendingWindowRestore {
    moved: Vec<(isize, WindowSnap)>,
    remaining_passes: u8,
}

struct SelectingSession {
    source_rect: ScreenRect,
    source_dpi: u32,
    detected: Vec<DetectedQr>,
    _overlay: SelectingOverlay,
}

struct CastingSession {
    source_rect: ScreenRect,
    tracked_rect: ScreenRect,
    frame_key: Vec<u8>,
    missing_since: Option<Instant>,
    current_poll_ms: u32,
    last_change_at: Option<Instant>,
    burst_updates: u32,
    track_hint: TrackHint,
    last_good_roi: Option<(ScreenRect, Vec<u8>)>,
    woke_internal_display: bool,
    clip_cursor_active: bool,
    pre_cast_windows: HashMap<isize, WindowSnap>,
    _display_guard: Option<TemporaryInternalDisplay>,
    cast_window: CastWindow,
    cast_frame: Option<CastingFrame>,
    stop_badge: Option<CastingBadge>,
}

enum Mode {
    Idle,
    Selecting(SelectingSession),
    Casting(Box<CastingSession>),
}

struct AppState {
    hwnd: HWND,
    config: AppConfig,
    elevated: bool,
    hotkey_label: String,
    hotkey_registered: bool,
    esc_hotkey_registered: bool,
    taskbar_created_msg: u32,
    tray_icon_size: usize,
    tray_light_theme: bool,
    vr_mode_active: bool,
    icon_idle: HICON,
    icon_active: HICON,
    power_notify_console: Option<HPOWERNOTIFY>,
    power_notify_monitor: Option<HPOWERNOTIFY>,
    touch: TouchController,
    mode: Mode,
    toast: Option<ToastBanner>,
    settings_window: Option<SettingsWindow>,
    settings_notice: Option<(String, bool)>,
    pending_window_restore: Option<PendingWindowRestore>,
}

impl AppState {
    fn new(hwnd: HWND, config: AppConfig, taskbar_created_msg: u32) -> Result<Self> {
        let tray_icon_size = current_tray_icon_size();
        let tray_light_theme = is_light_taskbar();
        let icon_idle = create_tray_icon(tray_icon_size, false, tray_light_theme)?;
        let icon_active = create_tray_icon(tray_icon_size, true, tray_light_theme)?;

        let mut app = Self {
            hwnd,
            config,
            elevated: is_elevated(),
            hotkey_label: String::new(),
            hotkey_registered: false,
            esc_hotkey_registered: false,
            taskbar_created_msg,
            tray_icon_size,
            tray_light_theme,
            vr_mode_active: false,
            icon_idle,
            icon_active,
            power_notify_console: None,
            power_notify_monitor: None,
            touch: TouchController::new(),
            mode: Mode::Idle,
            toast: None,
            settings_window: None,
            settings_notice: None,
            pending_window_restore: None,
        };

        // Allow Start Menu relaunch (Medium-IL) to ask an elevated High-IL
        // instance to bring up its Settings window across UIPI.
        unsafe {
            let _ = ChangeWindowMessageFilterEx(hwnd, WM_APP_OPEN_SETTINGS, MSGFLT_ALLOW, None);
        }

        app.register_hotkey();
        app.add_tray_icon();
        app.register_power_notifications();
        app.reconcile_touch();

        Ok(app)
    }

    fn unregister_hotkey(&mut self) {
        if self.hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
            }
            self.hotkey_registered = false;
        }
    }

    fn register_hotkey(&mut self) {
        self.unregister_hotkey();

        if let Some((mods, vk)) = self.config.hotkey.to_win32() {
            // SAFETY: Registers global hotkey for our controller window.
            if unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID, mods, vk) }.is_ok() {
                self.hotkey_registered = true;
                self.hotkey_label = self.config.hotkey.display_label();
                log_info!("Registered global hotkey: {}", self.hotkey_label);
                return;
            }
            log_warn!(
                "Failed to register configured hotkey {}; trying fallback Ctrl+Alt+Q",
                self.config.hotkey.display_label()
            );
        }

        let fallback_mods = MOD_NOREPEAT | MOD_CONTROL | MOD_ALT;
        if unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID, fallback_mods, u32::from(b'Q')) }
            .is_ok()
        {
            self.hotkey_registered = true;
            self.hotkey_label = "Ctrl+Alt+Q".into();
            log_info!("Registered fallback global hotkey: Ctrl+Alt+Q");
        } else {
            self.hotkey_registered = false;
            self.hotkey_label = tr().hotkey_conflict_short.into();
            log_warn!("Both primary and fallback hotkeys failed to register");
        }
    }

    fn try_apply_hotkey(&mut self, next: HotkeySpec) {
        let Some((mods, vk)) = next.to_win32() else {
            self.settings_notice = Some((tr().notice_invalid_hotkey.into(), true));
            self.register_hotkey();
            self.refresh_settings_window();
            return;
        };

        self.unregister_hotkey();
        if unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID, mods, vk) }.is_ok() {
            self.hotkey_registered = true;
            self.hotkey_label = next.display_label();
            self.config.hotkey = next;
            let _ = save_config(&self.config);
            self.settings_notice = Some((tr().notice_hotkey_updated(&self.hotkey_label), false));
            self.update_tray_icon();
            log_info!("Updated global hotkey to {}", self.hotkey_label);
        } else {
            self.settings_notice = Some((tr().notice_hotkey_in_use(&next.display_label()), true));
            self.register_hotkey();
        }
        self.refresh_settings_window();
    }

    fn set_language(&mut self, setting: LanguageSetting) {
        if self.config.language == setting {
            return;
        }
        self.config.language = setting;
        let _ = save_config(&self.config);
        let resolved = set_active_language(setting);
        if !self.hotkey_registered {
            self.hotkey_label = tr().hotkey_conflict_short.into();
        }
        self.settings_notice = None;
        self.update_tray_icon();
        self.refresh_settings_window();
        log_info!(
            "Switched language to {:?} (resolved={:?})",
            setting,
            resolved
        );
    }

    fn build_settings_snapshot(&self) -> SettingsSnapshot {
        let t = tr();
        let installed = is_fully_installed();
        let install_path_label = if installed {
            t.install_path_installed(&install_dir())
        } else {
            t.install_path_portable.into()
        };
        SettingsSnapshot {
            language: self.config.language,
            hotkey_label: self.hotkey_label.clone(),
            hotkey_registered: self.hotkey_registered,
            auto_disable_touch: self.config.auto_disable_touch,
            elevated: self.elevated,
            installed,
            install_path_label,
            touch_status_label: self.touch.status().label(),
            notice: self.settings_notice.clone(),
        }
    }

    fn open_settings_window(&mut self) {
        self.settings_notice = None;
        if let Some(win) = &self.settings_window {
            win.update(self.build_settings_snapshot());
            win.focus();
            return;
        }
        match SettingsWindow::show(self.hwnd, self.build_settings_snapshot()) {
            Ok(win) => self.settings_window = Some(win),
            Err(err) => log_error!("Failed to open settings window: {err:#}"),
        }
    }

    fn refresh_settings_window(&self) {
        if let Some(win) = &self.settings_window {
            win.update(self.build_settings_snapshot());
        }
    }

    fn register_power_notifications(&mut self) {
        const DEVICE_NOTIFY_WINDOW_HANDLE: REGISTER_NOTIFICATION_FLAGS =
            REGISTER_NOTIFICATION_FLAGS(0);
        // SAFETY: Registers power notifications for our valid top-level window.
        unsafe {
            if let Ok(h) = RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(self.hwnd.0),
                &GUID_CONSOLE_DISPLAY_STATE,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            ) {
                self.power_notify_console = Some(h);
            }
            if let Ok(h) = RegisterPowerSettingNotification(
                windows::Win32::Foundation::HANDLE(self.hwnd.0),
                &GUID_MONITOR_POWER_ON,
                DEVICE_NOTIFY_WINDOW_HANDLE,
            ) {
                self.power_notify_monitor = Some(h);
            }
        }
    }

    fn tray_tooltip(&self) -> String {
        let t = tr();
        match &self.mode {
            Mode::Idle => t.tray_tip_idle(&self.hotkey_label),
            Mode::Selecting(_) => t.tray_tip_selecting.into(),
            Mode::Casting(_) => t.tray_tip_casting.into(),
        }
    }

    fn add_tray_icon(&self) {
        let nid = self.build_nid();
        // SAFETY: Valid NOTIFYICONDATAW structure for our controller HWND.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
        }
    }

    fn update_tray_icon(&self) {
        let nid = self.build_nid();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    fn refresh_tray_icons_if_needed(&mut self) {
        let next_size = current_tray_icon_size();
        let next_light = is_light_taskbar();
        if next_size == self.tray_icon_size && next_light == self.tray_light_theme {
            return;
        }

        let Ok(next_idle) = create_tray_icon(next_size, false, next_light) else {
            return;
        };
        let Ok(next_active) = create_tray_icon(next_size, true, next_light) else {
            unsafe {
                let _ = DestroyIcon(next_idle);
            }
            return;
        };

        let old_idle = std::mem::replace(&mut self.icon_idle, next_idle);
        let old_active = std::mem::replace(&mut self.icon_active, next_active);
        self.tray_icon_size = next_size;
        self.tray_light_theme = next_light;
        self.update_tray_icon();

        unsafe {
            if !old_idle.is_invalid() {
                let _ = DestroyIcon(old_idle);
            }
            if !old_active.is_invalid() {
                let _ = DestroyIcon(old_active);
            }
        }

        log_info!(
            "Refreshed tray icons (size={}px, light_taskbar={})",
            next_size,
            next_light
        );
    }

    fn remove_tray_icon(&self) {
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    fn build_nid(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: if self.vr_mode_active {
                self.icon_active
            } else {
                self.icon_idle
            },
            ..Default::default()
        };

        let tip = self.tray_tooltip();
        for (dst, ch) in nid.szTip.iter_mut().zip(tip.encode_utf16().take(127)) {
            *dst = ch;
        }
        nid
    }

    fn reconcile_touch(&mut self) {
        let casting_woke_internal = matches!(
            &self.mode,
            Mode::Casting(c) if c.woke_internal_display
        );

        let vr_active = if casting_woke_internal {
            // Keep VR mode active (and Surface touchscreen disabled) while the
            // Surface screen is temporarily lit solely to display a QR code.
            true
        } else {
            match query_display_summary() {
                Ok(summary) => {
                    log_info!("Display summary: {:?}", summary);
                    summary.internal_off_external_only()
                }
                Err(err) => {
                    log_warn!("query_display_summary failed: {err:#}");
                    false
                }
            }
        };

        if self.vr_mode_active != vr_active {
            self.vr_mode_active = vr_active;
            self.update_tray_icon();
        }

        let should_disable = self.config.auto_disable_touch && vr_active;

        let status = self.touch.reconcile(should_disable).clone();
        log_info!(
            "Touch reconcile (vr_active={vr_active}, should_disable={should_disable}): {:?}",
            status
        );
        self.refresh_settings_window();
    }

    fn schedule_touch_reconcile(&self) {
        unsafe {
            let _ = SetTimer(Some(self.hwnd), TIMER_TOUCH_DEBOUNCE, 250, None);
        }
    }

    fn show_toast(&mut self, monitor_rect: ScreenRect, message: &str) {
        self.toast = None;
        if let Ok(banner) = ToastBanner::show(monitor_rect, message) {
            self.toast = Some(banner);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_TOAST_HIDE, 1800, None);
            }
        }
    }

    fn trigger_primary_action(&mut self) {
        match &self.mode {
            Mode::Idle => self.begin_qr_scan(),
            Mode::Selecting(_) => self.cancel_selecting(),
            Mode::Casting(_) => self.stop_casting("manual"),
        }
    }

    fn set_esc_hotkey(&mut self, enable: bool) {
        if enable == self.esc_hotkey_registered {
            return;
        }
        unsafe {
            if enable {
                if RegisterHotKey(
                    Some(self.hwnd),
                    HOTKEY_ESC_ID,
                    MOD_NOREPEAT,
                    u32::from(VK_ESCAPE.0),
                )
                .is_ok()
                {
                    self.esc_hotkey_registered = true;
                }
            } else {
                let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ESC_ID);
                self.esc_hotkey_registered = false;
            }
        }
    }

    fn begin_qr_scan(&mut self) {
        self.toast = None;

        let Some(source) = pick_source_monitor() else {
            log_warn!("No active monitor available for QR capture");
            return;
        };

        log_info!(
            "Starting full-screen QR scan on {} ({:?} dpi={})",
            source.gdi_name,
            source.rect,
            source.dpi
        );

        let captured = match capture_rect_gray(source.rect) {
            Ok(img) => img,
            Err(err) => {
                log_error!("Screen capture failed: {err:#}");
                self.show_toast(source.rect, tr().toast_capture_failed);
                return;
            }
        };

        let detected = detect_qr_codes(&captured, true);
        log_info!("QR scan complete: {} code(s) found", detected.len());

        if detected.is_empty() {
            self.show_toast(source.rect, tr().toast_no_qr_found);
            return;
        }

        let rects: Vec<ScreenRect> = detected.iter().map(|q| q.rect).collect();
        match SelectingOverlay::show(self.hwnd, source.rect, &rects) {
            Ok(overlay) => {
                self.mode = Mode::Selecting(SelectingSession {
                    source_rect: source.rect,
                    source_dpi: source.dpi,
                    detected,
                    _overlay: overlay,
                });
                self.set_esc_hotkey(true);
                self.update_tray_icon();
            }
            Err(err) => {
                log_error!("Failed to show selecting overlay: {err:#}");
                self.show_toast(source.rect, tr().toast_overlay_failed);
            }
        }
    }

    fn cancel_selecting(&mut self) {
        self.set_esc_hotkey(false);
        if matches!(self.mode, Mode::Selecting(_)) {
            self.mode = Mode::Idle;
            self.update_tray_icon();
        }
    }

    fn select_qr(&mut self, index: usize) {
        self.set_esc_hotkey(false);
        let sel = match std::mem::replace(&mut self.mode, Mode::Idle) {
            Mode::Selecting(sel) => sel,
            other => {
                self.mode = other;
                return;
            }
        };

        let SelectingSession {
            source_rect,
            source_dpi,
            detected,
            _overlay,
        } = sel;
        drop(_overlay);

        let Some(chosen) = detected.into_iter().nth(index) else {
            self.update_tray_icon();
            return;
        };

        log_info!(
            "User selected QR #{} at {:?} (payload {} bytes)",
            index,
            chosen.rect,
            chosen.payload.len()
        );

        let matrix = match chosen.to_cast_matrix() {
            Ok(m) => m,
            Err(err) => {
                log_error!("Failed to build QR matrix: {err:#}");
                self.show_toast(source_rect, tr().toast_encode_failed);
                self.update_tray_icon();
                return;
            }
        };

        // Snapshot top-level VR windows BEFORE waking the Surface display so if
        // the user moves a window during casting and Windows 11's topology
        // restoration snaps it back on exit, we can preserve the user's new pos.
        let pre_cast_windows = snapshot_top_level_windows(source_rect);

        let target = match prepare_internal_display_for_cast() {
            Ok(t) => t,
            Err(err) => {
                log_error!("Failed to wake internal display: {err:#}");
                self.show_toast(source_rect, tr().toast_wake_failed);
                self.update_tray_icon();
                return;
            }
        };

        let (
            display_guard,
            cast_rect,
            cast_dpi,
            woke_internal_display,
            click_to_dismiss,
            active_source_rect,
            tracked_rect,
        ) = match target {
            CastTarget::WokenInternal {
                guard,
                internal_rect,
                internal_dpi,
            } => {
                let updated_source = enumerate_monitors()
                    .into_iter()
                    .find(|m| {
                        !m.is_internal
                            && m.rect.width() == source_rect.width()
                            && m.rect.height() == source_rect.height()
                    })
                    .or_else(|| enumerate_monitors().into_iter().find(|m| !m.is_internal))
                    .map(|m| m.rect)
                    .unwrap_or(source_rect);
                let dx = updated_source.left - source_rect.left;
                let dy = updated_source.top - source_rect.top;
                let shifted_qr = ScreenRect {
                    left: chosen.rect.left + dx,
                    top: chosen.rect.top + dy,
                    right: chosen.rect.right + dx,
                    bottom: chosen.rect.bottom + dy,
                };
                (
                    Some(guard),
                    internal_rect,
                    internal_dpi,
                    true,
                    false,
                    updated_source,
                    shifted_qr,
                )
            }
            CastTarget::ExistingInternal {
                internal_rect,
                internal_dpi,
            } => (
                None,
                internal_rect,
                internal_dpi,
                false,
                true,
                source_rect,
                chosen.rect,
            ),
            CastTarget::NoInternalPanel => {
                let single_monitor = enumerate_monitors().len() <= 1;
                let preview = if single_monitor {
                    source_rect
                } else {
                    let side =
                        (source_rect.width().min(source_rect.height()) * 42 / 100).clamp(280, 480);
                    ScreenRect {
                        left: source_rect.right - side - 40,
                        top: source_rect.top + (source_rect.height() - side) / 2,
                        right: source_rect.right - 40,
                        bottom: source_rect.top + (source_rect.height() + side) / 2,
                    }
                };
                log_info!(
                    "No internal panel present (single_monitor={}); casting to {:?}",
                    single_monitor,
                    preview
                );
                (
                    None,
                    preview,
                    source_dpi,
                    false,
                    true,
                    source_rect,
                    chosen.rect,
                )
            }
        };

        // When only a single screen is active (or the cast window covers the
        // source screen), hide the source QR border and close badge so they
        // don't float awkwardly over the full-screen QR view; click/Esc still
        // dismisses cleanly while background QR sync keeps running.
        let hide_source_indicators =
            enumerate_monitors().len() <= 1 || cast_rect == active_source_rect;

        // Preserve the original QR code's visual size by matching DIPs across
        // source VR DPI and target Surface DPI (with a comfortable scan minimum).
        let orig_px = chosen.rect.width().max(chosen.rect.height()) as f32;
        let orig_dip = orig_px * (96.0 / source_dpi.max(96) as f32);
        let cast_scale = cast_dpi.max(96) as f32 / 96.0;
        let min_qr_px = (140.0 * cast_scale).round() as usize;
        let max_qr_px =
            ((cast_rect.width().min(cast_rect.height()) as f32) * 0.55).round() as usize;
        let target_qr_px = (orig_dip * cast_scale)
            .round()
            .clamp(min_qr_px as f32, max_qr_px.max(min_qr_px) as f32)
            as usize;

        log_info!(
            "Cast QR sizing: orig_px={} source_dpi={} cast_dpi={} -> target_qr_px={}",
            orig_px,
            source_dpi,
            cast_dpi,
            target_qr_px
        );

        let cast_window = match CastWindow::show(
            self.hwnd,
            cast_rect,
            &matrix,
            target_qr_px,
            click_to_dismiss,
        ) {
            Ok(w) => w,
            Err(err) => {
                log_error!("Failed to create CastWindow: {err:#}");
                drop(display_guard);
                self.show_toast(active_source_rect, tr().toast_cast_window_failed);
                self.update_tray_icon();
                return;
            }
        };

        let (cast_frame, stop_badge) = if hide_source_indicators {
            (None, None)
        } else {
            let frame = match CastingFrame::show(tracked_rect) {
                Ok(f) => f,
                Err(err) => {
                    log_error!("Failed to create CastingFrame: {err:#}");
                    drop(cast_window);
                    drop(display_guard);
                    self.update_tray_icon();
                    return;
                }
            };

            let badge = match CastingBadge::show(self.hwnd, tracked_rect, active_source_rect) {
                Ok(b) => b,
                Err(err) => {
                    log_error!("Failed to create CastingBadge: {err:#}");
                    drop(frame);
                    drop(cast_window);
                    drop(display_guard);
                    self.update_tray_icon();
                    return;
                }
            };

            (Some(frame), Some(badge))
        };

        // Keep cursor inside the VR display while the Surface internal screen is
        // temporarily lit so the pointer never slides off the VR monitor.
        let clip_cursor_active = if woke_internal_display {
            let vr_win_rect = active_source_rect.to_win32();
            unsafe { ClipCursor(Some(&vr_win_rect)) }.is_ok()
        } else {
            false
        };

        let idle_poll_ms = self.config.qr_poll_interval_ms.clamp(16, 2000);

        self.mode = Mode::Casting(Box::new(CastingSession {
            source_rect: active_source_rect,
            tracked_rect,
            frame_key: chosen.frame_key,
            missing_since: None,
            current_poll_ms: idle_poll_ms,
            last_change_at: None,
            burst_updates: 0,
            track_hint: TrackHint::default(),
            last_good_roi: None,
            woke_internal_display,
            clip_cursor_active,
            pre_cast_windows,
            _display_guard: display_guard,
            cast_window,
            cast_frame,
            stop_badge,
        }));

        if hide_source_indicators {
            self.set_esc_hotkey(true);
        }

        // Re-assert touch stays disabled while temporarily casting to Surface.
        self.reconcile_touch();
        self.update_tray_icon();

        // Skip ROI polling when a capturable full-screen cast window covers the
        // source QR (`--allow-capture` demo mode) so the cast window doesn't
        // falsely auto-dismiss after seeing itself.
        if !(hide_source_indicators && allow_window_capture()) {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_QR_SYNC, idle_poll_ms, None);
            }
        }
    }

    fn poll_qr_sync(&mut self) {
        let idle_poll_ms = self.config.qr_poll_interval_ms.clamp(16, 2000);
        let burst_poll_ms = QR_BURST_POLL_MS.min(idle_poll_ms);
        let miss_threshold = self.config.qr_miss_threshold.max(1);
        // Time-based disappearance threshold so high-frequency 30 FPS burst
        // polling still tolerates ~1s of brief frame transitions without
        // prematurely closing the cast.
        let miss_timeout =
            Duration::from_millis((u64::from(idle_poll_ms) * u64::from(miss_threshold)).max(600));
        let now = Instant::now();
        let mut should_stop_reason: Option<&'static str> = None;
        let mut next_timer_ms: Option<u32> = None;

        if let Mode::Casting(session) = &mut self.mode {
            // Re-assert cursor fence in case Windows cleared it transiently.
            if session.clip_cursor_active {
                let vr_win_rect = session.source_rect.to_win32();
                unsafe {
                    let _ = ClipCursor(Some(&vr_win_rect));
                }
            }

            // If VR monitor was unplugged mid-cast, exit cleanly.
            let monitors = enumerate_monitors();
            if !monitors.iter().any(|m| m.rect == session.source_rect) {
                should_stop_reason = Some("source_monitor_gone");
            } else {
                let pad_x = (session.tracked_rect.width() * 2 / 5).max(64);
                let pad_y = (session.tracked_rect.height() * 2 / 5).max(64);
                let roi = session
                    .tracked_rect
                    .padded_clamped(pad_x, pad_y, session.source_rect);

                match capture_rect_gray(roi) {
                    Ok(img) => {
                        let unchanged_pixels =
                            session
                                .last_good_roi
                                .as_ref()
                                .is_some_and(|(prev_roi, prev_luma)| {
                                    *prev_roi == roi && *prev_luma == img.luma
                                });

                        if unchanged_pixels {
                            session.missing_since = None;
                        } else {
                            let found = detect_qr_codes_for_tracking(&img, &mut session.track_hint);
                            let target_center = session.tracked_rect.center();

                            let best = found.into_iter().min_by_key(|q| {
                                let c = q.rect.center();
                                let dx = i64::from(c.0 - target_center.0);
                                let dy = i64::from(c.1 - target_center.1);
                                dx * dx + dy * dy
                            });

                            if let Some(qr) = best {
                                session.missing_since = None;
                                session.last_good_roi = Some((roi, img.luma));
                                if qr.rect != session.tracked_rect {
                                    session.tracked_rect = qr.rect;
                                    if let Some(frame) = &session.cast_frame {
                                        frame.reposition(qr.rect);
                                    }
                                    if let Some(badge) = &session.stop_badge {
                                        badge.reposition(qr.rect, session.source_rect);
                                    }
                                }

                                if qr.frame_key != session.frame_key
                                    && let Ok(matrix) = qr.to_cast_matrix()
                                {
                                    session.cast_window.update_qr(&matrix);
                                    session.frame_key = qr.frame_key;
                                    session.last_change_at = Some(now);
                                    session.burst_updates = session.burst_updates.saturating_add(1);

                                    if session.current_poll_ms != burst_poll_ms {
                                        session.current_poll_ms = burst_poll_ms;
                                        next_timer_ms = Some(burst_poll_ms);
                                        log_info!(
                                            "QR changed ({} bytes); entering burst sync ({}ms)",
                                            qr.payload.len(),
                                            burst_poll_ms
                                        );
                                    }
                                }
                            } else {
                                session.last_good_roi = None;
                                let since = *session.missing_since.get_or_insert(now);
                                if now.duration_since(since) >= miss_timeout {
                                    should_stop_reason = Some("qr_disappeared");
                                }
                            }
                        }
                    }
                    Err(err) => {
                        log_warn!("ROI capture during QR sync failed: {err:#}");
                        session.last_good_roi = None;
                        let since = *session.missing_since.get_or_insert(now);
                        if now.duration_since(since) >= miss_timeout {
                            should_stop_reason = Some("capture_failed");
                        }
                    }
                }

                // Wind down from 30 FPS burst polling back to idle poll once the
                // QR stays static for QR_BURST_HOLD.
                if should_stop_reason.is_none()
                    && session.current_poll_ms != idle_poll_ms
                    && session
                        .last_change_at
                        .is_some_and(|t| now.duration_since(t) >= QR_BURST_HOLD)
                {
                    log_info!(
                        "QR static again after {} update(s); returning to {}ms sync",
                        session.burst_updates,
                        idle_poll_ms
                    );
                    session.burst_updates = 0;
                    session.current_poll_ms = idle_poll_ms;
                    next_timer_ms = Some(idle_poll_ms);
                }
            }
        }

        if let Some(reason) = should_stop_reason {
            self.stop_casting(reason);
        } else if let Some(ms) = next_timer_ms {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_QR_SYNC, ms, None);
            }
        }
    }

    fn stop_casting(&mut self, reason: &str) {
        let session = match std::mem::replace(&mut self.mode, Mode::Idle) {
            Mode::Casting(c) => c,
            other => {
                self.mode = other;
                return;
            }
        };

        log_info!("Stopping QR cast (reason={reason})");
        self.set_esc_hotkey(false);

        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_QR_SYNC);
            if session.clip_cursor_active {
                let _ = ClipCursor(None);
            }
        }

        // Capture any top-level VR windows that the user moved/resized while
        // casting so we can re-apply their new positions if Windows 11's
        // topology restoration snaps them back after SetDisplayConfig.
        let moved_windows: Vec<(isize, WindowSnap)> =
            if session.woke_internal_display && reason != "shutdown" {
                let pre_restore = snapshot_top_level_windows(session.source_rect);
                pre_restore
                    .into_iter()
                    .filter(|(hwnd, now)| {
                        session
                            .pre_cast_windows
                            .get(hwnd)
                            .is_some_and(|before| before != now)
                    })
                    .collect()
            } else {
                Vec::new()
            };

        // Destroy UI windows BEFORE dropping the display guard so Surface goes
        // cleanly back to dark/off without stray windows moving onto VR.
        let CastingSession {
            cast_window,
            cast_frame,
            stop_badge,
            _display_guard,
            ..
        } = *session;
        drop(stop_badge);
        drop(cast_frame);
        drop(cast_window);
        drop(_display_guard);

        if !moved_windows.is_empty() {
            log_info!(
                "Tracking {} window(s) moved during cast to guard against topology snap-back",
                moved_windows.len()
            );
            self.pending_window_restore = Some(PendingWindowRestore {
                moved: moved_windows,
                remaining_passes: 2,
            });
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_WINDOW_POS_RESTORE, 220, None);
            }
        }

        self.update_tray_icon();
        self.schedule_touch_reconcile();
    }

    fn apply_pending_window_restore(&mut self) {
        let Some(mut pending) = self.pending_window_restore.take() else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_WINDOW_POS_RESTORE);
            }
            return;
        };

        // Never fight an active user drag.
        let lmb_down = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) } < 0;
        if !lmb_down {
            for &(raw_hwnd, desired) in &pending.moved {
                let hwnd = HWND(raw_hwnd as *mut _);
                unsafe {
                    if !IsWindow(Some(hwnd)).as_bool()
                        || !IsWindowVisible(hwnd).as_bool()
                        || IsIconic(hwnd).as_bool()
                    {
                        continue;
                    }
                    let mut rc = RECT::default();
                    if GetWindowRect(hwnd, &mut rc).is_err() {
                        continue;
                    }
                    let current = WindowSnap {
                        rect: ScreenRect::from_win32(rc),
                        maximized: IsZoomed(hwnd).as_bool(),
                    };
                    if current != desired {
                        if desired.maximized != current.maximized {
                            let _ = ShowWindow(
                                hwnd,
                                if desired.maximized {
                                    SW_MAXIMIZE
                                } else {
                                    SW_SHOWNOACTIVATE
                                },
                            );
                        }
                        if !desired.maximized {
                            let _ = SetWindowPos(
                                hwnd,
                                None,
                                desired.rect.left,
                                desired.rect.top,
                                desired.rect.width(),
                                desired.rect.height(),
                                SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                        log_info!(
                            "Preserved dragged window hwnd={raw_hwnd} at {:?} (max={})",
                            desired.rect,
                            desired.maximized
                        );
                    }
                }
            }
        }

        pending.remaining_passes = pending.remaining_passes.saturating_sub(1);
        if pending.remaining_passes > 0 {
            self.pending_window_restore = Some(pending);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_WINDOW_POS_RESTORE, 350, None);
            }
        } else {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_WINDOW_POS_RESTORE);
            }
        }
    }

    fn show_tray_menu(&mut self) {
        let t = tr();
        // Clean, user-focused tray menu grouped into:
        // 1) Actions  2) Toggles  3) Settings & Exit
        // SAFETY: Standard Win32 popup menu anchored at current cursor position.
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };

            // Actions
            let primary_label = match &self.mode {
                Mode::Casting(_) => t.menu_stop_cast(&self.hotkey_label),
                _ => t.menu_scan_qr(&self.hotkey_label),
            };
            append_item(menu, CMD_SCAN_OR_STOP, &primary_label, MF_STRING);

            // Toggles
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let auto_flags = MF_STRING
                | if self.config.auto_disable_touch {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            append_item(menu, CMD_TOGGLE_AUTO_TOUCH, t.tray_toggle_touch, auto_flags);

            // App
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            append_item(menu, CMD_OPEN_SETTINGS, t.tray_settings, MF_STRING);
            append_item(menu, CMD_EXIT, t.tray_exit, MF_STRING);

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            // Clamp anchor inside the monitor's work area so the bottom of the
            // menu sits flush above the taskbar instead of clipping behind it.
            let (mut anchor_x, mut anchor_y) = (pt.x, pt.y);
            let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                let work = mi.rcWork;
                anchor_x = anchor_x.clamp(work.left, work.right);
                anchor_y = anchor_y.clamp(work.top, work.bottom);
            }

            let _ = SetForegroundWindow(self.hwnd);
            let _ = TrackPopupMenuEx(
                menu,
                (TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_WORKAREA).0,
                anchor_x,
                anchor_y,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }

    fn toggle_auto_touch(&mut self) {
        self.config.auto_disable_touch = !self.config.auto_disable_touch;
        let _ = save_config(&self.config);
        self.settings_notice = None;
        self.reconcile_touch();
    }

    fn install_autostart(&mut self) {
        if self.elevated {
            match perform_self_install_and_launch() {
                Ok(()) => {
                    log_info!("Installed self to fixed directory and relaunched");
                    self.shutdown();
                    unsafe { PostQuitMessage(0) };
                }
                Err(err) => {
                    log_error!("Install self failed: {err:#}");
                    self.settings_notice = Some((tr().notice_install_failed.into(), true));
                    self.refresh_settings_window();
                }
            }
        } else if let Err(err) = launch_self_elevated("--install-self") {
            log_warn!("Elevated --install-self cancelled/failed: {err:#}");
            self.settings_notice = Some((tr().notice_uac_cancelled.into(), true));
            self.refresh_settings_window();
        } else {
            self.shutdown();
            unsafe { PostQuitMessage(0) };
        }
    }

    fn uninstall_autostart(&mut self) {
        if !confirm_uninstall_dialog() {
            return;
        }

        if self.elevated {
            // Stop casting and restore touchscreen before removing the program.
            self.shutdown();
            let from_install = is_running_from_install_dir();
            if let Err(err) = perform_uninstall(from_install) {
                log_error!("Uninstall failed: {err:#}");
            }
            unsafe { PostQuitMessage(0) };
        } else if let Err(err) = launch_self_elevated("--uninstall-self") {
            log_warn!("Elevated --uninstall-self cancelled/failed: {err:#}");
            self.settings_notice = Some((tr().notice_uac_cancelled.into(), true));
            self.refresh_settings_window();
        } else {
            self.shutdown();
            unsafe { PostQuitMessage(0) };
        }
    }

    fn relaunch_admin(&mut self) {
        if let Err(err) = launch_self_elevated("--replace") {
            log_warn!("Relaunch as admin cancelled/failed: {err:#}");
            self.settings_notice = Some((tr().notice_uac_cancelled.into(), true));
            self.refresh_settings_window();
        } else {
            self.shutdown();
            unsafe { PostQuitMessage(0) };
        }
    }

    fn handle_command(&mut self, cmd: usize) {
        match cmd {
            CMD_SCAN_OR_STOP => self.trigger_primary_action(),
            CMD_TOGGLE_AUTO_TOUCH => self.toggle_auto_touch(),
            CMD_OPEN_SETTINGS => self.open_settings_window(),
            CMD_EXIT => {
                self.shutdown();
                unsafe { PostQuitMessage(0) };
            }
            _ => {}
        }
    }

    fn shutdown(&mut self) {
        self.toast = None;
        self.settings_window = None;
        self.pending_window_restore = None;
        self.cancel_selecting();
        self.stop_casting("shutdown");
        self.touch.force_restore_all();

        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TOUCH_DEBOUNCE);
            let _ = KillTimer(Some(self.hwnd), TIMER_QR_SYNC);
            let _ = KillTimer(Some(self.hwnd), TIMER_TOAST_HIDE);
            let _ = KillTimer(Some(self.hwnd), TIMER_WINDOW_POS_RESTORE);
            self.unregister_hotkey();
            self.set_esc_hotkey(false);
            if let Some(h) = self.power_notify_console.take() {
                let _ = UnregisterPowerSettingNotification(h);
            }
            if let Some(h) = self.power_notify_monitor.take() {
                let _ = UnregisterPowerSettingNotification(h);
            }
            self.remove_tray_icon();
            if !self.icon_idle.is_invalid() {
                let _ = DestroyIcon(self.icon_idle);
                self.icon_idle = HICON::default();
            }
            if !self.icon_active.is_invalid() {
                let _ = DestroyIcon(self.icon_active);
                self.icon_active = HICON::default();
            }
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.shutdown();
    }
}

unsafe fn append_item(
    menu: windows::Win32::UI::WindowsAndMessaging::HMENU,
    id: usize,
    text: &str,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
) {
    let w = wide(text);
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(w.as_ptr()));
    }
}

fn enable_dark_mode_menus() {
    // Opt into Windows 10 1903+ / Windows 11 native dark-mode Win32 popup menus
    // via uxtheme.dll ordinals #135 (SetPreferredAppMode(AllowDark)) and #136
    // (FlushMenuThemes). Falls back cleanly if unavailable.
    let dll = wide("uxtheme.dll");
    // SAFETY: Standard dynamic lookup of documented Windows theme ordinals.
    unsafe {
        let Ok(hmod) = LoadLibraryW(PCWSTR(dll.as_ptr())) else {
            return;
        };
        if let Some(proc_ptr) = GetProcAddress(hmod, PCSTR(135usize as *const u8)) {
            let set_preferred_app_mode: unsafe extern "system" fn(i32) -> i32 =
                std::mem::transmute::<_, unsafe extern "system" fn(i32) -> i32>(proc_ptr);
            let _ = set_preferred_app_mode(1); // AllowDark
        }
        if let Some(proc_ptr) = GetProcAddress(hmod, PCSTR(136usize as *const u8)) {
            let flush_menu_themes: unsafe extern "system" fn() =
                std::mem::transmute::<_, unsafe extern "system" fn()>(proc_ptr);
            flush_menu_themes();
        }
        let _ = FreeLibrary(hmod);
    }
}

fn current_tray_icon_size() -> usize {
    let primary_dpi = enumerate_monitors()
        .into_iter()
        .find(|m| m.primary)
        .map(|m| m.dpi)
        .unwrap_or(96)
        .max(96);
    // SAFETY: Uses live primary monitor DPI instead of frozen process-startup DPI
    // so tray icon sharpness adapts immediately across Surface <-> VR DPI switches.
    unsafe { GetSystemMetricsForDpi(SM_CXSMICON, primary_dpi) }.clamp(16, 64) as usize
}

fn is_light_taskbar() -> bool {
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("SystemUsesLightTheme");
    let mut data: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: Reads HKCU DWORD value into stack u32 with exact byte length.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && data != 0
}

fn snapshot_top_level_windows(monitor_rect: ScreenRect) -> HashMap<isize, WindowSnap> {
    struct Collector {
        self_pid: u32,
        monitor_rect: ScreenRect,
        out: HashMap<isize, WindowSnap>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, data: LPARAM) -> BOOL {
        let c = unsafe { &mut *(data.0 as *mut Collector) };
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == c.self_pid {
                return BOOL(1);
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
            if (ex & WS_EX_TOOLWINDOW.0) != 0 {
                return BOOL(1);
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
                return BOOL(1);
            }
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_err() {
                return BOOL(1);
            }
            let rect = ScreenRect::from_win32(rc);
            if rect.width() < 80 || rect.height() < 60 {
                return BOOL(1);
            }
            let (cx, cy) = rect.center();
            if c.monitor_rect.contains(cx, cy) {
                c.out.insert(
                    hwnd.0 as isize,
                    WindowSnap {
                        rect,
                        maximized: IsZoomed(hwnd).as_bool(),
                    },
                );
            }
        }
        BOOL(1)
    }

    let mut collector = Collector {
        self_pid: std::process::id(),
        monitor_rect,
        out: HashMap::new(),
    };

    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM((&mut collector as *mut Collector) as isize),
        );
    }

    collector.out
}

pub fn run() -> Result<()> {
    enable_dark_mode_menus();
    let config = load_config();
    let class_name = wide(CONTROLLER_CLASS);
    let taskbar_msg_name = wide("TaskbarCreated");

    // SAFETY: Standard Win32 controller window registration and message loop.
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let taskbar_created_msg = RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr()));

        let wc = WNDCLASSW {
            lpfnWndProc: Some(controller_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .context("create controller window")?;

        let state = Box::new(AppState::new(hwnd, config, taskbar_created_msg)?);
        let raw = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

unsafe extern "system" fn controller_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut AppState };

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

    let app = unsafe { &mut *ptr };

    if app.taskbar_created_msg != 0 && msg == app.taskbar_created_msg {
        app.refresh_tray_icons_if_needed();
        app.add_tray_icon();
        return LRESULT(0);
    }

    match msg {
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ID => {
            app.trigger_primary_action();
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 as i32 == HOTKEY_ESC_ID => {
            match app.mode {
                Mode::Selecting(_) => app.cancel_selecting(),
                Mode::Casting(_) => app.stop_casting("esc"),
                Mode::Idle => app.set_esc_hotkey(false),
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            match event {
                WM_LBUTTONUP => app.trigger_primary_action(),
                WM_RBUTTONUP => app.show_tray_menu(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            app.handle_command(cmd);
            LRESULT(0)
        }
        WM_APP_QR_SELECTED => {
            app.select_qr(wparam.0);
            LRESULT(0)
        }
        WM_APP_OVERLAY_CANCELLED => {
            app.cancel_selecting();
            LRESULT(0)
        }
        WM_APP_STOP_CAST => {
            app.stop_casting("badge_click");
            LRESULT(0)
        }
        WM_APP_SETTINGS_CLOSED => {
            app.settings_window = None;
            app.settings_notice = None;
            if !app.hotkey_registered {
                app.register_hotkey();
            }
            LRESULT(0)
        }
        WM_APP_SETTINGS_TOGGLE_TOUCH => {
            app.toggle_auto_touch();
            LRESULT(0)
        }
        WM_APP_SETTINGS_RECORDING => {
            if wparam.0 != 0 {
                app.unregister_hotkey();
            } else if !app.hotkey_registered {
                app.register_hotkey();
            }
            LRESULT(0)
        }
        WM_APP_SETTINGS_APPLY_HOTKEY => {
            let pending = app
                .settings_window
                .as_ref()
                .and_then(SettingsWindow::take_pending_hotkey);
            if let Some(spec) = pending {
                app.try_apply_hotkey(spec);
            } else if !app.hotkey_registered {
                app.register_hotkey();
            }
            LRESULT(0)
        }
        WM_APP_SETTINGS_RESET_HOTKEY => {
            app.try_apply_hotkey(HotkeySpec::default());
            LRESULT(0)
        }
        WM_APP_SETTINGS_INSTALL_AUTOSTART => {
            app.install_autostart();
            LRESULT(0)
        }
        WM_APP_SETTINGS_UNINSTALL_AUTOSTART => {
            app.uninstall_autostart();
            LRESULT(0)
        }
        WM_APP_SETTINGS_RELAUNCH_ADMIN => {
            app.relaunch_admin();
            LRESULT(0)
        }
        WM_APP_SETTINGS_RESTORE_TOUCH => {
            app.touch.force_restore_all();
            app.settings_notice = Some((tr().notice_touch_restored.into(), false));
            app.refresh_settings_window();
            LRESULT(0)
        }
        WM_APP_SETTINGS_SET_LANGUAGE => {
            let lang = match wparam.0 {
                1 => LanguageSetting::En,
                2 => LanguageSetting::ZhCn,
                _ => LanguageSetting::Auto,
            };
            app.set_language(lang);
            LRESULT(0)
        }
        WM_APP_SETTINGS_OPEN_LOGS => {
            open_folder(&data_dir());
            LRESULT(0)
        }
        WM_APP_OPEN_SETTINGS => {
            app.open_settings_window();
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            enable_dark_mode_menus();
            app.refresh_tray_icons_if_needed();
            LRESULT(0)
        }
        WM_DPICHANGED => {
            app.refresh_tray_icons_if_needed();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            app.cancel_selecting();
            app.refresh_tray_icons_if_needed();
            app.schedule_touch_reconcile();
            LRESULT(0)
        }
        WM_DEVICECHANGE | WM_POWERBROADCAST => {
            app.schedule_touch_reconcile();
            LRESULT(0)
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_TOUCH_DEBOUNCE => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_TOUCH_DEBOUNCE);
                    }
                    app.refresh_tray_icons_if_needed();
                    app.reconcile_touch();
                }
                TIMER_QR_SYNC => app.poll_qr_sync(),
                TIMER_TOAST_HIDE => {
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_TOAST_HIDE);
                    }
                    app.toast = None;
                }
                TIMER_WINDOW_POS_RESTORE => {
                    app.apply_pending_window_restore();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                app.shutdown();
            }
            LRESULT(0)
        }
        WM_CLOSE | WM_DESTROY => {
            app.shutdown();
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

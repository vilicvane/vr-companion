#![cfg_attr(not(test), windows_subsystem = "windows")]

mod app;
mod canvas;
mod capture;
mod cast_window;
mod config;
mod display;
mod elevation;
mod i18n;
mod logging;
mod overlay;
mod popup_menu;
mod qr;
mod settings_window;
mod touch;
mod wxacode;

use elevation::{
    close_existing_instance, confirm_relaunch_admin_dialog, disable_autostart,
    enable_elevated_autostart, enable_standard_autostart, is_elevated, launch_self_elevated,
    notify_existing_open_settings, sync_autostart_mode, wide,
};
use std::{thread, time::Duration};
use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE},
        System::Threading::CreateMutexW,
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::FindWindowW,
        },
    },
    core::PCWSTR,
};

const INSTANCE_MUTEX: &str = "Local\\VRCompanion.SingleInstance";

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Releases mutex handle owned by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn is_another_instance_running() -> bool {
    let class_name = wide(app::CONTROLLER_CLASS);
    unsafe {
        FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null()).is_ok_and(|h| !h.is_invalid())
    }
}

fn acquire_single_instance(replace_existing: bool) -> Option<SingleInstanceGuard> {
    if replace_existing {
        close_existing_instance(app::CONTROLLER_CLASS, app::WM_APP_REQUEST_EXIT);
    }

    let name = wide(INSTANCE_MUTEX);
    for attempt in 0..30 {
        // SAFETY: Named mutex creation on the current session namespace.
        let Ok(handle) = (unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }) else {
            return None;
        };

        let exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if !exists {
            return Some(SingleInstanceGuard(handle));
        }

        unsafe {
            let _ = CloseHandle(handle);
        }

        if !replace_existing || attempt == 29 {
            return None;
        }
        thread::sleep(Duration::from_millis(100));
    }

    None
}

fn main() {
    logging::init();
    let mut initial_config = config::load_config();
    i18n::set_active_language(initial_config.language);

    // Always enable Per-Monitor V2 DPI awareness so all screen rectangles,
    // BitBlt captures, overlays, and SetDisplayConfig coordinates are physical pixels.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    std::panic::set_hook(Box::new(|info| {
        log_error!("PANIC: {info}");
        // Last-resort safety restore of touchscreen on unexpected panic.
        let mut touch = touch::TouchController::new();
        touch.force_restore_all();
    }));

    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag_restore_touch = args.iter().any(|a| a == "--restore-touch");
    let flag_cleanup = args.iter().any(|a| a == "--cleanup");
    let flag_enable_autostart = args.iter().any(|a| a == "--enable-autostart");
    let flag_disable_autostart = args.iter().any(|a| a == "--disable-autostart");
    let flag_allow_capture = args.iter().any(|a| a == "--allow-capture");
    let flag_enable_touch_guard = args.iter().any(|a| a == "--enable-touch-guard");
    let flag_open_settings = args.iter().any(|a| a == "--open-settings");
    let flag_replace =
        args.iter().any(|a| a == "--replace") || flag_allow_capture || flag_enable_touch_guard;

    if flag_allow_capture {
        overlay::set_allow_window_capture(true);
    }

    if flag_restore_touch {
        let mut touch = touch::TouchController::new();
        touch.force_restore_all();
        log_info!("CLI --restore-touch finished: {:?}", touch.status());
        return;
    }

    // Invoked by the Windows installer/uninstaller before removing program files.
    if flag_cleanup {
        close_existing_instance(app::CONTROLLER_CLASS, app::WM_APP_REQUEST_EXIT);
        let mut touch = touch::TouchController::new();
        touch.force_restore_all();
        if let Err(err) = disable_autostart() {
            log_warn!("CLI --cleanup autostart removal returned: {err:#}");
        }
        log_info!("CLI --cleanup completed");
        return;
    }

    if flag_enable_autostart {
        let res = if initial_config.auto_disable_touch && is_elevated() {
            enable_elevated_autostart()
        } else {
            enable_standard_autostart()
        };
        if let Err(err) = res {
            log_error!("CLI --enable-autostart failed: {err:#}");
        }
        return;
    }

    if flag_disable_autostart {
        if let Err(err) = disable_autostart() {
            log_error!("CLI --disable-autostart failed: {err:#}");
        }
        return;
    }

    if flag_enable_touch_guard {
        if is_elevated() {
            if !initial_config.auto_disable_touch {
                initial_config.auto_disable_touch = true;
                let _ = config::save_config(&initial_config);
            }
            sync_autostart_mode(true);
            log_info!("CLI --enable-touch-guard enabled touch guard as administrator");
        } else {
            log_warn!("CLI --enable-touch-guard invoked without administrator privileges");
        }
    }

    // If another instance is already running and we're not replacing it, just
    // focus its Settings window and exit cleanly.
    if !flag_replace && is_another_instance_running() {
        notify_existing_open_settings(app::CONTROLLER_CLASS, app::WM_APP_OPEN_SETTINGS);
        log_info!("Another VR Companion instance is already running; opened its settings");
        return;
    }

    // If the user previously turned on Touch Guard (e.g. existing config.json
    // after reinstalling or launching from Start Menu) and we started without
    // admin rights, offer a concise elevation relaunch — preserving
    // `--open-settings` when launched from the installer.
    if !flag_allow_capture && initial_config.auto_disable_touch && !is_elevated() {
        let relaunch_args = if flag_open_settings {
            "--replace --open-settings"
        } else {
            "--replace"
        };
        if confirm_relaunch_admin_dialog() && launch_self_elevated(relaunch_args).is_ok() {
            return;
        }
    }

    // Keep autostart aligned with the active exe path & privilege mode after
    // reinstall or elevated relaunch (upgrading installer's HKCU\Run entry to
    // the UAC-free elevated scheduled task automatically when Touch Guard is on).
    if is_elevated()
        && initial_config.auto_disable_touch
        && (flag_replace || elevation::is_standard_autostart_installed())
    {
        sync_autostart_mode(true);
    }

    let Some(_instance) = acquire_single_instance(flag_replace) else {
        notify_existing_open_settings(app::CONTROLLER_CLASS, app::WM_APP_OPEN_SETTINGS);
        log_info!("Another VR Companion instance holds the mutex; opened its settings");
        return;
    };

    log_info!(
        "VR Companion starting (elevated={}, touch_guard={}, allow_capture={}, exe={:?})",
        is_elevated(),
        initial_config.auto_disable_touch,
        flag_allow_capture,
        std::env::current_exe().ok()
    );

    if let Err(err) = app::run(flag_open_settings) {
        log_error!("VR Companion exited with error: {err:#}");
    }
}

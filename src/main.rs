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
mod qr;
mod settings_window;
mod touch;

use elevation::{
    LaunchAction, close_existing_instance, handle_startup_install_or_update,
    perform_self_install_and_launch, perform_uninstall, wide,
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
        close_existing_instance(app::CONTROLLER_CLASS);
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
    i18n::set_active_language(config::load_config().language);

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
    let flag_install_self = args
        .iter()
        .any(|a| a == "--install-self" || a == "--install-task");
    let flag_uninstall_self = args
        .iter()
        .any(|a| a == "--uninstall-self" || a == "--uninstall-task");
    let flag_restore_touch = args.iter().any(|a| a == "--restore-touch");
    let flag_allow_capture = args.iter().any(|a| a == "--allow-capture");
    let flag_replace = args.iter().any(|a| a == "--replace") || flag_allow_capture;

    if flag_allow_capture {
        overlay::set_allow_window_capture(true);
    }

    if flag_restore_touch {
        let mut touch = touch::TouchController::new();
        touch.force_restore_all();
        log_info!("CLI --restore-touch finished: {:?}", touch.status());
        return;
    }

    if flag_uninstall_self {
        let mut touch = touch::TouchController::new();
        touch.force_restore_all();
        match perform_uninstall(false) {
            Ok(()) => log_info!("CLI --uninstall-self succeeded"),
            Err(err) => log_error!("CLI --uninstall-self failed: {err:#}"),
        }
        return;
    }

    if flag_install_self {
        match perform_self_install_and_launch() {
            Ok(()) => log_info!("CLI --install-self succeeded"),
            Err(err) => log_error!("CLI --install-self failed: {err:#}"),
        }
        return;
    }

    // Check first-run install / update BEFORE acquiring the single-instance
    // mutex so double-clicking a newer downloaded binary can seamlessly upgrade
    // an already-running installed instance.
    if !flag_replace {
        let running = is_another_instance_running();
        if matches!(
            handle_startup_install_or_update(running),
            LaunchAction::ExitNow
        ) {
            return;
        }
    }

    let Some(_instance) = acquire_single_instance(flag_replace) else {
        elevation::notify_existing_open_settings(app::CONTROLLER_CLASS, app::WM_APP_OPEN_SETTINGS);
        log_info!("Another VR Companion instance is already running; opened its settings");
        return;
    };

    log_info!(
        "VR Companion starting (elevated={}, from_install={}, allow_capture={}, exe={:?})",
        elevation::is_elevated(),
        elevation::is_running_from_install_dir(),
        flag_allow_capture,
        std::env::current_exe().ok()
    );

    if let Err(err) = app::run() {
        log_error!("VR Companion exited with error: {err:#}");
    }
}

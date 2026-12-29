use crate::{
    canvas::{Rgba, Surface},
    log_info, log_warn,
};
use anyhow::{Context, Result, bail};
use std::{ffi::OsStr, mem::size_of, os::windows::ffi::OsStrExt, path::Path, sync::Once};
use windows::{
    Win32::{
        Foundation::{COLORREF, CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
                CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, DIB_RGB_COLORS,
                DT_CALCRECT, DT_CENTER, DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE,
                DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint,
                FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_MEDIUM, FW_NORMAL,
                FW_SEMIBOLD, GetDC, GetMonitorInfoW, HFONT, HGDIOBJ, InvalidateRect,
                MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, PAINTSTRUCT, ReleaseDC,
                SRCCOPY, SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor, TRANSPARENT,
            },
        },
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            LibraryLoader::GetModuleHandleW,
            Registry::{
                HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
                RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW,
                RegOpenKeyExW, RegSetValueExW,
            },
            TaskScheduler::{
                ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
            },
            Threading::{GetCurrentProcess, OpenProcessToken, WaitForSingleObject},
            Variant::VARIANT,
        },
        UI::{
            HiDpi::{
                AdjustWindowRectExForDpi, GetDpiForMonitor, GetSystemMetricsForDpi,
                MDT_EFFECTIVE_DPI,
            },
            Input::KeyboardAndMouse::{
                TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN, VK_SPACE,
            },
            Shell::{
                SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGSI_ICON, SHGSI_ICONLOCATION,
                SHGetStockIconInfo, SHSTOCKICONINFO, SIID_SHIELD, ShellExecuteExW, ShellExecuteW,
            },
            WindowsAndMessaging::{
                CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyIcon,
                DestroyWindow, DispatchMessageW, DrawIconEx, FindWindowW, GWLP_USERDATA,
                GetClientRect, GetCursorPos, GetMessageW, GetWindowLongPtrW, HICON, ICON_BIG,
                ICON_SMALL, IDC_ARROW, IDC_HAND, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR,
                LR_SHARED, LoadCursorW, LoadImageW, MSG, PostMessageW, PostQuitMessage,
                PrivateExtractIconsW, RegisterClassW, SM_CXICON, SM_CXSMICON, SM_CYICON,
                SM_CYSMICON, SW_SHOW, SW_SHOWNORMAL, SendMessageW, SetCursor, SetForegroundWindow,
                SetWindowLongPtrW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_CLOSE,
                WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
                WM_NCDESTROY, WM_PAINT, WM_SETCURSOR, WM_SETICON, WNDCLASSW, WS_CAPTION,
                WS_OVERLAPPED, WS_SYSMENU,
            },
        },
    },
    core::{BOOL, BSTR, PCWSTR},
};

pub const SCHEDULED_TASK_NAME: &str = "VRCompanion";
const RUN_REG_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_REG_VALUE: &str = "VRCompanion";
const CONFIRM_DIALOG_CLASS: &str = "VRCompanionAdminConfirmDialog";
const WM_MOUSELEAVE: u32 = 0x02A3;

static REGISTER_CONFIRM_CLASS: Once = Once::new();

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self> {
        // SAFETY: Standard STA COM initialization for TaskScheduler calls.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            bail!("CoInitializeEx failed: {:?}", hr)
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Balances our own successful CoInitializeEx on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();

    // SAFETY: Query-only read of current process token elevation.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }

        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
        .is_ok();

        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

pub fn launch_self_elevated(args: &str) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let verb = wide("runas");
    let file = wide(exe.as_os_str());
    let params = wide(args);

    // SAFETY: ShellExecuteW with null-terminated wide strings.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            if args.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(params.as_ptr())
            },
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };

    if (result.0 as isize) <= 32 {
        bail!(
            "UAC elevation failed or was cancelled (code={})",
            result.0 as isize
        );
    }

    Ok(())
}

/// Launches the current executable elevated via `ShellExecuteExW` and waits
/// for the short-lived elevated helper process (e.g. `--disable-autostart` or
/// `--restore-touch`) to exit before returning so the caller reads updated state.
pub fn run_self_elevated_and_wait(args: &str) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    let verb = wide("runas");
    let file = wide(exe.as_os_str());
    let params = wide(args);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params.as_ptr())
        },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: Valid null-terminated wide strings live across ShellExecuteExW.
    unsafe {
        ShellExecuteExW(&mut sei).context("UAC elevation failed or was cancelled")?;
        if !sei.hProcess.is_invalid() {
            let _ = WaitForSingleObject(sei.hProcess, 10_000);
            let _ = CloseHandle(sei.hProcess);
        }
    }

    Ok(())
}

fn connect_task_root_folder() -> Result<windows::Win32::System::TaskScheduler::ITaskFolder> {
    // SAFETY: Caller holds an active ComGuard on this thread.
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
            .context("CoCreateInstance(TaskScheduler)")?;
        let empty = VARIANT::default();
        service
            .Connect(&empty, &empty, &empty, &empty)
            .context("ITaskService::Connect")?;
        let root = BSTR::from("\\");
        service.GetFolder(&root).context("ITaskService::GetFolder")
    }
}

pub fn is_elevated_autostart_installed() -> bool {
    let Ok(_com) = ComGuard::init() else {
        return false;
    };
    let Ok(folder) = connect_task_root_folder() else {
        return false;
    };
    let name = BSTR::from(SCHEDULED_TASK_NAME);
    // SAFETY: Read-only lookup of our scheduled task via Task Scheduler 2.0 COM.
    unsafe { folder.GetTask(&name).is_ok() }
}

pub fn is_standard_autostart_installed() -> bool {
    let subkey = wide(RUN_REG_SUBKEY);
    let value = wide(RUN_REG_VALUE);
    // SAFETY: Read-only existence probe of HKCU\...\Run\VRCompanion.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            None,
        )
        .is_ok()
    }
}

pub fn is_autostart_installed() -> bool {
    is_elevated_autostart_installed() || is_standard_autostart_installed()
}

pub fn enable_standard_autostart() -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    install_standard_autostart(&exe)
}

pub fn install_standard_autostart(exe_path: &Path) -> Result<()> {
    let subkey = wide(RUN_REG_SUBKEY);
    let value = wide(RUN_REG_VALUE);
    let cmd = wide(format!("\"{}\"", exe_path.display()));
    let mut hkey = HKEY::default();
    // SAFETY: Standard per-user HKCU Run key registration (no admin required).
    unsafe {
        let open_res = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        );
        if open_res.is_err() {
            bail!("RegCreateKeyExW(HKCU\\...\\Run) failed: {:?}", open_res);
        }
        let byte_slice =
            std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * size_of::<u16>());
        let set_res = RegSetValueExW(hkey, PCWSTR(value.as_ptr()), None, REG_SZ, Some(byte_slice));
        let _ = RegCloseKey(hkey);
        if set_res.is_err() {
            bail!("RegSetValueExW(VRCompanion) failed: {:?}", set_res);
        }
    }
    log_info!(
        "Registered standard HKCU Run autostart for {}",
        exe_path.display()
    );
    Ok(())
}

pub fn uninstall_standard_autostart() {
    let subkey = wide(RUN_REG_SUBKEY);
    let value = wide(RUN_REG_VALUE);
    let mut hkey = HKEY::default();
    // SAFETY: Removes our HKCU Run value if present.
    unsafe {
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegDeleteValueW(hkey, PCWSTR(value.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
}

pub fn enable_elevated_autostart() -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    install_autostart_task(&exe)?;
    uninstall_standard_autostart();
    log_info!(
        "Registered elevated scheduled task autostart for {}",
        exe.display()
    );
    Ok(())
}

pub fn disable_autostart() -> Result<()> {
    uninstall_standard_autostart();
    if is_elevated_autostart_installed() {
        uninstall_autostart_task()?;
        log_info!("Deleted scheduled task {SCHEDULED_TASK_NAME}");
    }
    Ok(())
}

/// Keeps existing sign-in startup aligned with whether Touch Guard requires
/// elevation (upgrading `HKCU\Run` -> elevated task when enabled, or cleanly
/// downgrading back to `HKCU\Run` when disabled while elevated).
pub fn sync_autostart_mode(want_elevated: bool) {
    if !is_autostart_installed() {
        return;
    }
    if want_elevated {
        if is_elevated()
            && let Err(err) = enable_elevated_autostart()
        {
            log_warn!("Failed to upgrade autostart to elevated task: {err:#}");
        }
    } else if is_elevated() {
        if let Err(err) = enable_standard_autostart() {
            log_warn!("Failed to register standard autostart on downgrade: {err:#}");
            return;
        }
        if is_elevated_autostart_installed()
            && let Err(err) = uninstall_autostart_task()
        {
            log_warn!("Failed to remove elevated scheduled task on downgrade: {err:#}");
        }
    }
}

pub fn install_autostart_task(exe_path: &Path) -> Result<()> {
    let user = current_user_id();
    let exe_escaped = xml_escape(&exe_path.to_string_lossy());
    let user_escaped = xml_escape(&user);

    // Battery-friendly logon task with HighestAvailable privileges so Surface
    // running on battery starts automatically without UAC prompts and is never
    // killed after 72h or when unplugged.
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>VR Companion: Auto-touch guard and screen code caster</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user_escaped}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user_escaped}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>"{exe_escaped}"</Command>
    </Exec>
  </Actions>
</Task>
"#
    );

    let _com = ComGuard::init()?;
    let folder = connect_task_root_folder()?;
    let name = BSTR::from(SCHEDULED_TASK_NAME);
    let xml_bstr = BSTR::from(xml);
    let empty = VARIANT::default();

    // SAFETY: Native Task Scheduler 2.0 COM registration without spawning schtasks.exe.
    unsafe {
        folder
            .RegisterTask(
                &name,
                &xml_bstr,
                TASK_CREATE_OR_UPDATE.0,
                &empty,
                &empty,
                TASK_LOGON_INTERACTIVE_TOKEN,
                &empty,
            )
            .context("ITaskFolder::RegisterTask")?;
    }

    Ok(())
}

pub fn uninstall_autostart_task() -> Result<()> {
    let _com = ComGuard::init()?;
    let folder = connect_task_root_folder()?;
    let name = BSTR::from(SCHEDULED_TASK_NAME);

    // SAFETY: Native Task Scheduler 2.0 COM task deletion.
    unsafe {
        folder
            .DeleteTask(&name, 0)
            .context("ITaskFolder::DeleteTask")?;
    }

    Ok(())
}

pub fn close_existing_instance(controller_class: &str, request_exit_msg: u32) {
    let class_name = wide(controller_class);
    // SAFETY: Finds our own controller window and posts both the UIPI-allowed
    // exit message (works Medium-IL -> High-IL) and WM_CLOSE (older builds).
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null())
            && !hwnd.is_invalid()
        {
            let _ = PostMessageW(Some(hwnd), request_exit_msg, WPARAM(0), LPARAM(0));
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn notify_existing_open_settings(controller_class: &str, open_settings_msg: u32) -> bool {
    let class_name = wide(controller_class);
    // SAFETY: Finds our existing controller window and asks it to show Settings.
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null())
            && !hwnd.is_invalid()
        {
            let _ = PostMessageW(Some(hwnd), open_settings_msg, WPARAM(0), LPARAM(0));
            return true;
        }
    }
    false
}

pub fn open_folder(path: &Path) {
    let verb = wide("open");
    let file = wide(path.as_os_str());
    // SAFETY: ShellExecuteW opening a directory path in Explorer.
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// =============================================================================
// Formal, Concise Carbon Dark Elevation Confirmation Dialog
// =============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum DialogBtn {
    Continue,
    Cancel,
}

struct CarbonConfirmState {
    heading: String,
    body: String,
    btn_continue: String,
    btn_cancel: String,
    scale: f32,
    shield_icon: HICON,
    shield_px: i32,
    divider_y: i32,
    continue_rc: RECT,
    cancel_rc: RECT,
    hovered: Option<DialogBtn>,
    pressed: Option<DialogBtn>,
    tracking_leave: bool,
    accepted: bool,
    done: bool,
}

/// Loads Windows's official UAC security shield (`SIID_SHIELD`, e.g. from
/// `imageres.dll`) at exact DPI pixel size `px × px` so it renders crisp at
/// every display scale factor.
fn load_windows_uac_shield(px: i32) -> HICON {
    let px = px.max(16);
    // SAFETY: Queries stock icon location via SHGetStockIconInfo and extracts
    // exact high-DPI icon size via PrivateExtractIconsW, falling back to SHGSI_ICON.
    unsafe {
        let mut sii = SHSTOCKICONINFO {
            cbSize: size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        if SHGetStockIconInfo(SIID_SHIELD, SHGSI_ICONLOCATION, &mut sii).is_ok() {
            let mut hicons = [HICON::default()];
            let mut ids = [0u32];
            let count = PrivateExtractIconsW(
                &sii.szPath,
                sii.iIcon,
                px,
                px,
                Some(&mut hicons),
                Some(ids.as_mut_ptr()),
                0,
            );
            if count > 0 && !hicons[0].is_invalid() {
                return hicons[0];
            }
        }

        let mut fallback = SHSTOCKICONINFO {
            cbSize: size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        if SHGetStockIconInfo(SIID_SHIELD, SHGSI_ICON, &mut fallback).is_ok() {
            return fallback.hIcon;
        }
        HICON::default()
    }
}

impl CarbonConfirmState {
    fn hit_test(&self, x: i32, y: i32) -> Option<DialogBtn> {
        if pt_in_rect(self.continue_rc, x, y) {
            Some(DialogBtn::Continue)
        } else if pt_in_rect(self.cancel_rc, x, y) {
            Some(DialogBtn::Cancel)
        } else {
            None
        }
    }
}

#[inline]
const fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

#[inline]
const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

unsafe fn make_dialog_font(face_name: &str, px: i32, weight: i32) -> HFONT {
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

fn ensure_confirm_dialog_class() {
    REGISTER_CONFIRM_CLASS.call_once(|| {
        // SAFETY: Registers the elevation confirmation dialog class once.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class_w = wide(CONFIRM_DIALOG_CLASS);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(confirm_dialog_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: PCWSTR(class_w.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        }
    });
}

/// Shows a formal, concise Carbon Dark confirmation dialog before requesting
/// administrator privileges to enable Touch Guard.
pub fn confirm_enable_touch_guard_dialog(autostart_enabled: bool) -> bool {
    let t = crate::i18n::tr();
    let body = if autostart_enabled {
        t.dialog_admin_enable_touch_with_startup
    } else {
        t.dialog_admin_enable_touch
    };
    show_carbon_confirm_dialog("VR Companion", t.dialog_admin_title, body)
}

/// Shows a formal confirmation dialog when Touch Guard is already enabled in
/// config but the app was launched without administrator privileges.
pub fn confirm_relaunch_admin_dialog() -> bool {
    let t = crate::i18n::tr();
    show_carbon_confirm_dialog(
        "VR Companion",
        t.dialog_admin_title,
        t.dialog_admin_relaunch_body,
    )
}

fn show_carbon_confirm_dialog(window_title: &str, heading: &str, body: &str) -> bool {
    ensure_confirm_dialog_class();
    let t = crate::i18n::tr();

    // SAFETY: Standard Win32 modal dialog window using Carbon Dark surfaces.
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let mut dpi_x = 96u32;
        let mut dpi_y = 96u32;
        let dpi = if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok() {
            dpi_x.max(96)
        } else {
            96
        };
        let sc = dpi as f32 / 96.0;
        let s = |dip: f32| (dip * sc).round() as i32;

        let client_w = s(424.0);
        let pad_x = s(22.0);
        let pad_top = s(22.0);
        let shield_px = s(28.0);
        let shield_col = shield_px + s(14.0);
        let text_w = client_w - pad_x * 2 - shield_col;

        // Pre-measure wrapped body height with exact UI font so layout is pixel-exact.
        let ui_face = crate::i18n::ui_font_name();
        let body_font = make_dialog_font(ui_face, s(13.0), FW_NORMAL.0 as i32);
        let hdc = GetDC(None);
        let old_f = SelectObject(hdc, HGDIOBJ(body_font.0));
        let mut body_u16: Vec<u16> = body.encode_utf16().collect();
        let mut calc = RECT {
            left: 0,
            top: 0,
            right: text_w,
            bottom: 0,
        };
        let _ = DrawTextW(
            hdc,
            &mut body_u16,
            &mut calc,
            DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
        );
        let _ = SelectObject(hdc, old_f);
        let _ = ReleaseDC(None, hdc);
        let _ = DeleteObject(HGDIOBJ(body_font.0));

        let heading_h = s(22.0);
        let heading_gap = s(8.0);
        let body_text_h = (calc.bottom - calc.top).max(s(20.0));
        let divider_y = pad_top + heading_h + heading_gap + body_text_h + s(22.0);
        let footer_h = s(56.0);
        let client_h = divider_y + 1 + footer_h;

        let btn_w = s(84.0);
        let btn_h = s(30.0);
        let btn_gap = s(8.0);
        let btn_y = divider_y + 1 + (footer_h - btn_h) / 2;
        let continue_x = client_w - pad_x - btn_w;
        let cancel_x = continue_x - btn_gap - btn_w;

        let continue_rc = RECT {
            left: continue_x,
            top: btn_y,
            right: continue_x + btn_w,
            bottom: btn_y + btn_h,
        };
        let cancel_rc = RECT {
            left: cancel_x,
            top: btn_y,
            right: cancel_x + btn_w,
            bottom: btn_y + btn_h,
        };

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut outer = RECT {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        let _ = AdjustWindowRectExForDpi(&mut outer, style, false, WINDOW_EX_STYLE(0), dpi);
        let win_w = outer.right - outer.left;
        let win_h = outer.bottom - outer.top;
        let win_x = work.left + ((work.right - work.left) - win_w) / 2;
        let win_y = work.top + ((work.bottom - work.top) - win_h) / 2;

        let shield_icon = load_windows_uac_shield(shield_px);
        let state = Box::new(CarbonConfirmState {
            heading: heading.to_owned(),
            body: body.to_owned(),
            btn_continue: t.dialog_btn_continue.to_owned(),
            btn_cancel: t.dialog_btn_cancel.to_owned(),
            scale: sc,
            shield_icon,
            shield_px,
            divider_y,
            continue_rc,
            cancel_rc,
            hovered: None,
            pressed: None,
            tracking_leave: false,
            accepted: false,
            done: false,
        });

        let class_w = wide(CONFIRM_DIALOG_CLASS);
        let title_w = wide(window_title);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            style,
            win_x,
            win_y,
            win_w,
            win_h,
            None,
            None,
            Some(hinst.into()),
            None,
        ) else {
            return false;
        };

        // Match Carbon Dark title bar seamlessly.
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );
        let caption_color = rgb(22, 22, 22);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&caption_color as *const COLORREF).cast(),
            size_of::<COLORREF>() as u32,
        );

        // Apply embedded V2 app icon to titlebar & taskbar button.
        let big_cx = GetSystemMetricsForDpi(SM_CXICON, dpi).max(32);
        let big_cy = GetSystemMetricsForDpi(SM_CYICON, dpi).max(32);
        let sm_cx = GetSystemMetricsForDpi(SM_CXSMICON, dpi).max(16);
        let sm_cy = GetSystemMetricsForDpi(SM_CYSMICON, dpi).max(16);
        if let Ok(h) = LoadImageW(
            Some(hinst.into()),
            IDI_APPLICATION,
            IMAGE_ICON,
            big_cx,
            big_cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        ) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(h.0 as isize)),
            );
        }
        if let Ok(h) = LoadImageW(
            Some(hinst.into()),
            IDI_APPLICATION,
            IMAGE_ICON,
            sm_cx,
            sm_cy,
            LR_DEFAULTCOLOR | LR_SHARED,
        ) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(h.0 as isize)),
            );
        }

        let state_ptr = Box::into_raw(state);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(Some(hwnd), None, false);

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
        let accepted = state.accepted;
        let _ = DestroyWindow(hwnd);
        if !state.shield_icon.is_invalid() {
            let _ = DestroyIcon(state.shield_icon);
        }
        accepted
    }
}

unsafe extern "system" fn confirm_dialog_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CarbonConfirmState };
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let state = unsafe { &mut *ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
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
        WM_SETCURSOR => {
            let cur_id = if state.hovered.is_some() {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            unsafe {
                if let Ok(cur) = LoadCursorW(None, cur_id) {
                    SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            state.pressed = state.hit_test(x, y);
            unsafe {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let pressed = state.pressed.take();
            let hit = state.hit_test(x, y);
            if let Some(btn) = pressed
                && hit == Some(btn)
            {
                state.accepted = btn == DialogBtn::Continue;
                state.done = true;
            } else {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_RETURN.0 || vk == VK_SPACE.0 {
                state.accepted = true;
                state.done = true;
                return LRESULT(0);
            }
            if vk == VK_ESCAPE.0 {
                state.accepted = false;
                state.done = true;
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_PAINT => {
            paint_carbon_confirm_dialog(hwnd, state);
            LRESULT(0)
        }
        WM_CLOSE => {
            state.accepted = false;
            state.done = true;
            LRESULT(0)
        }
        WM_NCDESTROY => {
            state.done = true;
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_carbon_confirm_dialog(hwnd: HWND, state: &CarbonConfirmState) {
    let mut ps = PAINTSTRUCT::default();
    let mut crc = RECT::default();
    let sc = state.scale;
    let s = |dip: f32| (dip * sc).round() as i32;

    // SAFETY: Double-buffered Carbon Dark surface + ClearType GDI text.
    unsafe {
        let hdc = BeginPaint(hwnd, &mut ps);
        let _ = GetClientRect(hwnd, &mut crc);
        let w = (crc.right - crc.left).max(1) as usize;
        let h = (crc.bottom - crc.top).max(1) as usize;

        let mut surface = Surface::new(w, h);
        // Body surface (#202020) + 1px divider (#333333) + Footer (#161616)
        surface.clear(Rgba::new(32, 32, 32, 255));
        surface.fill_rect_opaque(
            0,
            state.divider_y,
            w as i32,
            state.divider_y + 1,
            Rgba::new(51, 51, 51, 255),
        );
        surface.fill_rect_opaque(
            0,
            state.divider_y + 1,
            w as i32,
            h as i32,
            Rgba::new(22, 22, 22, 255),
        );

        // Cancel button (Carbon Gray 80)
        let cancel_bg = if state.pressed == Some(DialogBtn::Cancel) {
            Rgba::new(45, 45, 45, 255)
        } else if state.hovered == Some(DialogBtn::Cancel) {
            Rgba::new(76, 76, 76, 255)
        } else {
            Rgba::new(57, 57, 57, 255)
        };
        let cancel_border = if state.hovered == Some(DialogBtn::Cancel) {
            Rgba::new(111, 111, 111, 255)
        } else {
            Rgba::new(82, 82, 82, 255)
        };
        draw_dialog_btn(
            &mut surface,
            state.cancel_rc,
            4.0 * sc,
            cancel_bg,
            cancel_border,
        );

        // Continue button (High-contrast Carbon monochrome)
        let cont_bg = if state.pressed == Some(DialogBtn::Continue) {
            Rgba::new(198, 198, 198, 255)
        } else if state.hovered == Some(DialogBtn::Continue) {
            Rgba::new(224, 224, 224, 255)
        } else {
            Rgba::new(244, 244, 244, 255)
        };
        draw_dialog_btn(&mut surface, state.continue_rc, 4.0 * sc, cont_bg, cont_bg);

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

        let ui_face = crate::i18n::ui_font_name();
        let f_heading = make_dialog_font(ui_face, s(14.5), FW_SEMIBOLD.0 as i32);
        let f_body = make_dialog_font(ui_face, s(13.0), FW_NORMAL.0 as i32);
        let f_btn = make_dialog_font(ui_face, s(12.5), FW_MEDIUM.0 as i32);

        let _ = SetBkMode(mem_dc, TRANSPARENT);
        let pad_x = s(22.0);
        let pad_top = s(22.0);
        let text_x = pad_x + state.shield_px + s(14.0);
        let text_right = w as i32 - pad_x;

        // Official Windows 11 UAC Security Shield icon
        if !state.shield_icon.is_invalid() {
            let _ = DrawIconEx(
                mem_dc,
                pad_x,
                pad_top - s(2.0),
                state.shield_icon,
                state.shield_px,
                state.shield_px,
                0,
                None,
                DI_NORMAL,
            );
        }

        // Heading
        let old_f = SelectObject(mem_dc, HGDIOBJ(f_heading.0));
        let _ = SetTextColor(mem_dc, rgb(244, 244, 244));
        let mut h_rc = RECT {
            left: text_x,
            top: pad_top,
            right: text_right,
            bottom: pad_top + s(22.0),
        };
        let mut h_u16: Vec<u16> = state.heading.encode_utf16().collect();
        let _ = DrawTextW(
            mem_dc,
            &mut h_u16,
            &mut h_rc,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        // Body
        let _ = SelectObject(mem_dc, HGDIOBJ(f_body.0));
        let _ = SetTextColor(mem_dc, rgb(198, 198, 198));
        let mut b_rc = RECT {
            left: text_x,
            top: pad_top + s(30.0),
            right: text_right,
            bottom: state.divider_y - s(16.0),
        };
        let mut b_u16: Vec<u16> = state.body.encode_utf16().collect();
        let _ = DrawTextW(
            mem_dc,
            &mut b_u16,
            &mut b_rc,
            DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_EDITCONTROL,
        );

        // Buttons
        let _ = SelectObject(mem_dc, HGDIOBJ(f_btn.0));
        let _ = SetTextColor(mem_dc, rgb(244, 244, 244));
        let mut cancel_rc = state.cancel_rc;
        let mut cancel_u16: Vec<u16> = state.btn_cancel.encode_utf16().collect();
        let _ = DrawTextW(
            mem_dc,
            &mut cancel_u16,
            &mut cancel_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        let _ = SetTextColor(mem_dc, rgb(22, 22, 22));
        let mut cont_rc = state.continue_rc;
        let mut cont_u16: Vec<u16> = state.btn_continue.encode_utf16().collect();
        let _ = DrawTextW(
            mem_dc,
            &mut cont_u16,
            &mut cont_rc,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );

        let _ = SelectObject(mem_dc, old_f);
        let _ = BitBlt(hdc, 0, 0, w as i32, h as i32, Some(mem_dc), 0, 0, SRCCOPY);

        let _ = DeleteObject(HGDIOBJ(f_heading.0));
        let _ = DeleteObject(HGDIOBJ(f_body.0));
        let _ = DeleteObject(HGDIOBJ(f_btn.0));
        let _ = SelectObject(mem_dc, old_bmp);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn draw_dialog_btn(surface: &mut Surface, rc: RECT, radius: f32, bg: Rgba, border: Rgba) {
    surface.fill_rounded_rect(
        rc.left as f32,
        rc.top as f32,
        rc.right as f32,
        rc.bottom as f32,
        radius,
        bg,
    );
    surface.stroke_rounded_rect(
        rc.left as f32 + 0.5,
        rc.top as f32 + 0.5,
        rc.right as f32 - 0.5,
        rc.bottom as f32 - 0.5,
        radius,
        1.0,
        border,
    );
}

fn current_user_id() -> String {
    let domain = std::env::var("USERDOMAIN").unwrap_or_default();
    let user = std::env::var("USERNAME").unwrap_or_default();
    if !domain.is_empty() && !user.is_empty() {
        format!("{domain}\\{user}")
    } else {
        user
    }
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn wide<S: AsRef<OsStr>>(s: S) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

use crate::{log_info, log_warn, logging::data_dir};
use anyhow::{Context, Result, bail};
use std::{
    ffi::OsStr,
    fs,
    mem::size_of,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::Duration,
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, LPARAM, RPC_E_CHANGED_MODE, WPARAM},
        Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation},
        Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW},
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, IPersistFile,
            },
            LibraryLoader::GetModuleHandleW,
            TaskScheduler::{
                ITaskService, TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TaskScheduler,
            },
            Threading::{GetCurrentProcess, OpenProcessToken},
            Variant::VARIANT,
        },
        UI::{
            Shell::{IShellLinkW, ShellExecuteW, ShellLink},
            WindowsAndMessaging::{
                FindWindowW, IDI_APPLICATION, IDYES, MB_ICONWARNING, MB_SETFOREGROUND, MB_USERICON,
                MB_YESNO, MSGBOXPARAMSW, MessageBoxIndirectW, MessageBoxW, PostMessageW,
                SW_SHOWNORMAL, WM_CLOSE,
            },
        },
    },
    core::{BSTR, Interface, PCWSTR},
};

pub const SCHEDULED_TASK_NAME: &str = "VRCompanion";
const DETACHED_PROCESS: u32 = 0x0000_0008;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self> {
        // SAFETY: Standard STA COM initialization for TaskScheduler / ShellLink calls.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            // Thread already initialized COM in MTA; COM calls still work cleanly.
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

/// Fixed per-user install directory: `%LOCALAPPDATA%\Programs\vr-companion`.
pub fn install_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.is_empty()
    {
        return PathBuf::from(local).join("Programs").join("vr-companion");
    }
    data_dir().join("bin")
}

/// Canonical installed executable path:
/// `%LOCALAPPDATA%\Programs\vr-companion\vr-companion.exe`.
pub fn installed_exe_path() -> PathBuf {
    install_dir().join("vr-companion.exe")
}

/// Start Menu shortcut path:
/// `%APPDATA%\Microsoft\Windows\Start Menu\Programs\VR Companion.lnk`.
pub fn start_menu_shortcut_path() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    if appdata.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("VR Companion.lnk"),
    )
}

pub fn create_start_menu_shortcut(exe_path: &Path) -> Result<()> {
    let Some(lnk_path) = start_menu_shortcut_path() else {
        bail!("APPDATA environment variable is unavailable");
    };
    if let Some(parent) = lnk_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let _com = ComGuard::init()?;
    let target_w = wide(exe_path.as_os_str());
    let work_dir_w = exe_path.parent().map(|p| wide(p.as_os_str()));
    let desc_w = wide(crate::i18n::tr().shortcut_description);
    let lnk_w = wide(lnk_path.as_os_str());

    // SAFETY: Standard IShellLinkW + IPersistFile shortcut creation.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .context("CoCreateInstance(ShellLink)")?;
        link.SetPath(PCWSTR(target_w.as_ptr()))
            .context("IShellLinkW::SetPath")?;
        if let Some(dir) = &work_dir_w {
            link.SetWorkingDirectory(PCWSTR(dir.as_ptr()))
                .context("IShellLinkW::SetWorkingDirectory")?;
        }
        link.SetDescription(PCWSTR(desc_w.as_ptr()))
            .context("IShellLinkW::SetDescription")?;
        link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)
            .context("IShellLinkW::SetIconLocation")?;

        let persist: IPersistFile = link.cast().context("QueryInterface(IPersistFile)")?;
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .context("IPersistFile::Save")?;
    }

    log_info!("Created Start Menu shortcut: {}", lnk_path.display());
    Ok(())
}

pub fn remove_start_menu_shortcut() {
    if let Some(lnk_path) = start_menu_shortcut_path()
        && lnk_path.exists()
    {
        if let Err(err) = fs::remove_file(&lnk_path) {
            log_warn!(
                "Failed to remove Start Menu shortcut {}: {err:#}",
                lnk_path.display()
            );
        } else {
            log_info!("Removed Start Menu shortcut: {}", lnk_path.display());
        }
    }
}

pub fn is_running_from_install_dir() -> bool {
    let Ok(cur) = std::env::current_exe() else {
        return false;
    };
    paths_equal_ci(&cur, &installed_exe_path())
}

pub fn is_fully_installed() -> bool {
    is_autostart_installed() && installed_exe_path().is_file()
}

pub fn installed_binary_matches_current() -> bool {
    let Ok(cur) = std::env::current_exe() else {
        return false;
    };
    let dst = installed_exe_path();
    if paths_equal_ci(&cur, &dst) {
        return true;
    }
    files_identical(&cur, &dst)
}

fn paths_equal_ci(a: &Path, b: &Path) -> bool {
    let na = fs::canonicalize(a).unwrap_or_else(|_| a.to_path_buf());
    let nb = fs::canonicalize(b).unwrap_or_else(|_| b.to_path_buf());
    na.to_string_lossy()
        .eq_ignore_ascii_case(&nb.to_string_lossy())
}

fn files_identical(a: &Path, b: &Path) -> bool {
    let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) else {
        return false;
    };
    if ma.len() != mb.len() {
        return false;
    }
    match (fs::read(a), fs::read(b)) {
        (Ok(ba), Ok(bb)) => ba == bb,
        _ => false,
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

pub fn launch_exe_elevated(exe: &Path, args: &str) -> Result<()> {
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

pub fn launch_self_elevated(args: &str) -> Result<()> {
    let exe = std::env::current_exe().context("resolve current executable path")?;
    launch_exe_elevated(&exe, args)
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

pub fn is_autostart_installed() -> bool {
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

pub fn close_existing_instance(controller_class: &str) {
    let class_name = wide(controller_class);
    // SAFETY: Finds our own controller window and requests clean shutdown.
    unsafe {
        if let Ok(hwnd) = FindWindowW(PCWSTR(class_name.as_ptr()), PCWSTR::null())
            && !hwnd.is_invalid()
        {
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

pub enum LaunchAction {
    /// Continue starting normally inside this process.
    Continue,
    /// Handed off to elevated installer/updater or existing instance; exit now.
    ExitNow,
}

/// Handles first-run installation, seamless update when launching a new binary
/// outside the install directory, and admin relaunch when started unelevated.
/// Must run BEFORE acquiring the single-instance mutex so double-clicking a new
/// downloaded exe can offer to upgrade an already-running installed instance.
pub fn handle_startup_install_or_update(already_running: bool) -> LaunchAction {
    let from_install = is_running_from_install_dir();
    let installed = is_fully_installed();
    let elevated = is_elevated();

    // Case 1: Running from the canonical install directory with admin rights
    // (normal logon task boot or post-install launch) -> start silently, or
    // open Settings if already running.
    if from_install && elevated {
        if already_running {
            notify_existing_open_settings(
                crate::app::CONTROLLER_CLASS,
                crate::app::WM_APP_OPEN_SETTINGS,
            );
            return LaunchAction::ExitNow;
        }
        return LaunchAction::Continue;
    }

    // Case 2: User launched a binary from outside the install dir (e.g. Downloads)
    // and an installation already exists -> offer one-click update if different.
    if !from_install && installed {
        if !installed_binary_matches_current() {
            let t = crate::i18n::tr();
            if show_app_confirm_dialog(t.dialog_update_title, &t.dialog_update_body(&install_dir()))
            {
                if elevated {
                    if let Err(err) = perform_self_install_and_launch() {
                        log_warn!("Direct elevated update failed: {err:#}");
                    }
                    return LaunchAction::ExitNow;
                }
                if launch_self_elevated("--install-self").is_ok() {
                    return LaunchAction::ExitNow;
                }
            }
            return if already_running {
                LaunchAction::ExitNow
            } else {
                LaunchAction::Continue
            };
        }

        // Identical binary launched outside install dir: if already running,
        // bring up Settings so clicking the icon feels responsive.
        if already_running {
            notify_existing_open_settings(
                crate::app::CONTROLLER_CLASS,
                crate::app::WM_APP_OPEN_SETTINGS,
            );
            return LaunchAction::ExitNow;
        }
        if !elevated {
            let t = crate::i18n::tr();
            if show_app_confirm_dialog("VR Companion", t.dialog_launch_installed_body)
                && launch_exe_elevated(&installed_exe_path(), "--replace").is_ok()
            {
                return LaunchAction::ExitNow;
            }
        }
        return LaunchAction::Continue;
    }

    // Case 3: Already running from Start Menu / install dir without elevation -> open Settings!
    if from_install && already_running {
        notify_existing_open_settings(
            crate::app::CONTROLLER_CLASS,
            crate::app::WM_APP_OPEN_SETTINGS,
        );
        return LaunchAction::ExitNow;
    }

    // Case 4: Not installed yet (fresh launch) -> prompt to self-install with admin rights.
    if !installed && !already_running {
        let t = crate::i18n::tr();
        if show_app_confirm_dialog(
            t.dialog_install_title,
            &t.dialog_install_body(&install_dir()),
        ) {
            if elevated {
                if let Err(err) = perform_self_install_and_launch() {
                    log_warn!("Direct elevated install failed: {err:#}");
                } else {
                    return LaunchAction::ExitNow;
                }
            } else if launch_self_elevated("--install-self").is_ok() {
                return LaunchAction::ExitNow;
            }
        }
        return LaunchAction::Continue;
    }

    // Case 5: Running from the install dir manually without elevation -> offer admin relaunch.
    if from_install && !elevated && !already_running {
        let t = crate::i18n::tr();
        if show_app_confirm_dialog("VR Companion", t.dialog_relaunch_admin_body)
            && launch_self_elevated("--replace").is_ok()
        {
            return LaunchAction::ExitNow;
        }
    }

    LaunchAction::Continue
}

/// Shows a Yes/No confirmation dialog displaying our embedded `V2` app icon
/// (`IDI_APPLICATION` = 32512) instead of the generic Windows system icon.
fn show_app_confirm_dialog(title: &str, body: &str) -> bool {
    let title_w = wide(title);
    let body_w = wide(body);
    // SAFETY: Standard Win32 MessageBoxIndirectW using our own module handle & icon ID.
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let params = MSGBOXPARAMSW {
            cbSize: size_of::<MSGBOXPARAMSW>() as u32,
            hwndOwner: Default::default(),
            hInstance: hinst.into(),
            lpszText: PCWSTR(body_w.as_ptr()),
            lpszCaption: PCWSTR(title_w.as_ptr()),
            dwStyle: MB_YESNO | MB_USERICON | MB_SETFOREGROUND,
            lpszIcon: IDI_APPLICATION,
            ..Default::default()
        };
        MessageBoxIndirectW(&params) == IDYES
    }
}

/// Copies the current executable into `%LOCALAPPDATA%\Programs\vr-companion\vr-companion.exe`,
/// creates the Start Menu shortcut, registers the elevated logon scheduled task
/// via native Task Scheduler 2.0 COM, and launches the installed binary.
pub fn perform_self_install_and_launch() -> Result<()> {
    let src = std::env::current_exe().context("resolve current executable path")?;
    let dir = install_dir();
    let dst = installed_exe_path();

    fs::create_dir_all(&dir).with_context(|| format!("create install dir {}", dir.display()))?;

    if !paths_equal_ci(&src, &dst) {
        // Close any running instance first so the destination exe is unlocked.
        close_existing_instance(crate::app::CONTROLLER_CLASS);

        let mut copied = false;
        let mut last_err = None;
        for _ in 0..30 {
            match fs::copy(&src, &dst) {
                Ok(_) => {
                    copied = true;
                    break;
                }
                Err(err) => {
                    last_err = Some(err);
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
        if !copied {
            bail!(
                "copy {} -> {} failed: {:?}",
                src.display(),
                dst.display(),
                last_err
            );
        }
        log_info!("Installed binary to {}", dst.display());
    }

    install_autostart_task(&dst)?;
    log_info!("Registered scheduled task pointing to {}", dst.display());

    if let Err(err) = create_start_menu_shortcut(&dst) {
        log_warn!("Failed to create Start Menu shortcut: {err:#}");
    }

    // Spawn the canonical installed copy directly (inherits our elevated token).
    Command::new(&dst)
        .arg("--replace")
        .creation_flags(DETACHED_PROCESS)
        .spawn()
        .with_context(|| format!("launch installed binary {}", dst.display()))?;

    Ok(())
}

pub fn confirm_uninstall_dialog() -> bool {
    let t = crate::i18n::tr();
    let title = wide(t.dialog_uninstall_title);
    let body = wide(t.dialog_uninstall_body(&install_dir()));
    let answer = unsafe {
        MessageBoxW(
            None,
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_SETFOREGROUND,
        )
    };
    answer == IDYES
}

/// Removes the scheduled task, Start Menu shortcut, and installed binary
/// using only native Windows APIs (no `cmd.exe` / `schtasks.exe` child shells).
pub fn perform_uninstall(running_from_installed_copy: bool) -> Result<()> {
    if is_autostart_installed() {
        uninstall_autostart_task()?;
        log_info!("Deleted scheduled task {SCHEDULED_TASK_NAME}");
    }

    remove_start_menu_shortcut();

    let dir = install_dir();
    let dst = installed_exe_path();

    if running_from_installed_copy {
        // Native Windows installer cleanup: mark the currently running exe and
        // its folder for automatic removal on next reboot with zero cmd.exe spawn.
        let dst_w = wide(dst.as_os_str());
        let dir_w = wide(dir.as_os_str());
        // SAFETY: Valid null-terminated wide paths with MOVEFILE_DELAY_UNTIL_REBOOT.
        unsafe {
            let _ = MoveFileExW(
                PCWSTR(dst_w.as_ptr()),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            );
            let _ = MoveFileExW(
                PCWSTR(dir_w.as_ptr()),
                PCWSTR::null(),
                MOVEFILE_DELAY_UNTIL_REBOOT,
            );
        }
        log_info!(
            "Scheduled native MoveFileExW cleanup on reboot for {}",
            dst.display()
        );
    } else if dst.exists() {
        close_existing_instance(crate::app::CONTROLLER_CLASS);
        for _ in 0..25 {
            if fs::remove_file(&dst).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = fs::remove_dir(&dir);
        log_info!("Removed installed binary {}", dst.display());
    }

    Ok(())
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
    <Description>VR Companion: Surface auto-touch guard and QR screen caster</Description>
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

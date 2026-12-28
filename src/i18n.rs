use crate::config::LanguageSetting;
use std::{
    path::Path,
    sync::atomic::{AtomicU8, Ordering},
};
use windows::Win32::Globalization::GetUserDefaultUILanguage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    En,
    ZhCn,
}

static ACTIVE_LOCALE: AtomicU8 = AtomicU8::new(0); // 0 = unset, 1 = En, 2 = ZhCn

pub fn detect_system_locale() -> Locale {
    // SAFETY: Read-only Win32 UI language identifier query.
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    let primary_lang = lang_id & 0x03FF;
    // LANG_CHINESE = 0x04
    if primary_lang == 0x04 {
        Locale::ZhCn
    } else {
        Locale::En
    }
}

pub fn resolve_locale(setting: LanguageSetting) -> Locale {
    match setting {
        LanguageSetting::Auto => detect_system_locale(),
        LanguageSetting::En => Locale::En,
        LanguageSetting::ZhCn => Locale::ZhCn,
    }
}

pub fn set_active_language(setting: LanguageSetting) -> Locale {
    let locale = resolve_locale(setting);
    ACTIVE_LOCALE.store(
        match locale {
            Locale::En => 1,
            Locale::ZhCn => 2,
        },
        Ordering::Release,
    );
    locale
}

pub fn current_locale() -> Locale {
    match ACTIVE_LOCALE.load(Ordering::Acquire) {
        1 => Locale::En,
        2 => Locale::ZhCn,
        _ => set_active_language(LanguageSetting::Auto),
    }
}

pub fn tr() -> &'static Strings {
    match current_locale() {
        Locale::En => &EN,
        Locale::ZhCn => &ZH_CN,
    }
}

pub struct Strings {
    // App & shortcuts
    pub shortcut_description: &'static str,

    // Tray tooltip & menu
    pub tray_tip_selecting: &'static str,
    pub tray_tip_casting: &'static str,
    pub tray_scan_qr: &'static str,
    pub tray_stop_cast: &'static str,
    pub tray_toggle_touch: &'static str,
    pub tray_settings: &'static str,
    pub tray_exit: &'static str,
    pub hotkey_conflict_short: &'static str,

    // Toasts
    pub toast_capture_failed: &'static str,
    pub toast_no_qr_found: &'static str,
    pub toast_overlay_failed: &'static str,
    pub toast_encode_failed: &'static str,
    pub toast_wake_failed: &'static str,
    pub toast_cast_window_failed: &'static str,

    // Touch status labels
    pub touch_enabled: &'static str,
    pub touch_no_device: &'static str,
    pub touch_needs_admin: &'static str,

    // Startup & uninstall dialogs
    pub dialog_update_title: &'static str,
    pub dialog_install_title: &'static str,
    pub dialog_uninstall_title: &'static str,
    pub dialog_launch_installed_body: &'static str,
    pub dialog_relaunch_admin_body: &'static str,

    // Settings window
    pub settings_title: &'static str,
    pub card_hotkey_title: &'static str,
    pub card_hotkey_sub: &'static str,
    pub hotkey_recording_hint: &'static str,
    pub btn_change_hotkey: &'static str,
    pub btn_cancel_recording: &'static str,
    pub btn_reset_default: &'static str,

    pub card_touch_title: &'static str,
    pub card_touch_sub: &'static str,

    pub card_language_title: &'static str,
    pub card_language_sub: &'static str,
    pub lang_auto: &'static str,
    pub lang_en: &'static str,
    pub lang_zh: &'static str,

    pub card_install_title: &'static str,
    pub perm_admin_installed: &'static str,
    pub perm_admin_portable: &'static str,
    pub perm_user_installed: &'static str,
    pub perm_user_portable: &'static str,
    pub install_path_portable: &'static str,
    pub btn_install: &'static str,
    pub btn_relaunch_admin: &'static str,
    pub btn_restore_touch: &'static str,
    pub btn_uninstall: &'static str,
    pub link_open_logs: &'static str,

    // Inline settings notices
    pub notice_invalid_hotkey: &'static str,
    pub notice_record_modifier_hint: &'static str,
    pub notice_install_failed: &'static str,
    pub notice_uac_cancelled: &'static str,
    pub notice_touch_restored: &'static str,
}

impl Strings {
    pub fn tray_tip_idle(&self, hotkey: &str) -> String {
        format!("VR Companion ({hotkey})")
    }

    pub fn menu_scan_qr(&self, hotkey: &str) -> String {
        format!("{} ({hotkey})", self.tray_scan_qr)
    }

    pub fn menu_stop_cast(&self, hotkey: &str) -> String {
        format!("{} ({hotkey})", self.tray_stop_cast)
    }

    pub fn touch_disabled_by_us(&self, count: usize) -> String {
        match current_locale() {
            Locale::En => format!("Touchscreen: Disabled ({count} HID node(s))"),
            Locale::ZhCn => format!("触控状态：已自动禁用（{count} 个触屏节点）"),
        }
    }

    pub fn touch_error(&self, detail: &str) -> String {
        match current_locale() {
            Locale::En => format!("Touchscreen: Error ({detail})"),
            Locale::ZhCn => format!("触控状态：异常（{detail}）"),
        }
    }

    pub fn install_path_installed(&self, dir: &Path) -> String {
        match current_locale() {
            Locale::En => format!("Location: {}", dir.display()),
            Locale::ZhCn => format!("安装位置：{}", dir.display()),
        }
    }

    pub fn notice_hotkey_updated(&self, label: &str) -> String {
        match current_locale() {
            Locale::En => format!("Shortcut updated: {label}"),
            Locale::ZhCn => format!("已更新快捷键：{label}"),
        }
    }

    pub fn notice_hotkey_in_use(&self, label: &str) -> String {
        match current_locale() {
            Locale::En => format!("{label} is already in use by another app"),
            Locale::ZhCn => format!("{label} 已被其他程序占用，请更换组合"),
        }
    }

    pub fn dialog_update_body(&self, dir: &Path) -> String {
        match current_locale() {
            Locale::En => format!(
                "VR Companion is already installed, and this executable is a different version.\n\nUpdate the installation below and restart?\n{}\n\n(You can freely delete this downloaded file afterward.)",
                dir.display()
            ),
            Locale::ZhCn => format!(
                "检测到电脑已安装 VR Companion，当前文件与已安装版本不同。\n\n是否覆盖更新到以下固定目录并自动重启？\n{}\n\n（更新完成后可自由删除下载目录中的安装包）",
                dir.display()
            ),
        }
    }

    pub fn dialog_install_body(&self, dir: &Path) -> String {
        match current_locale() {
            Locale::En => format!(
                "VR Companion needs administrator privileges to automatically disable the Surface touchscreen when the internal display is off.\n\nInstall to the fixed directory below, add a Start Menu shortcut, and enable UAC-free startup?\n{}\n\n(You can delete or move this file after installation. Click No to run temporarily in standard mode; you can install anytime in Settings.)",
                dir.display()
            ),
            Locale::ZhCn => format!(
                "VR Companion 需要管理员权限才能在 Surface 关屏时自动禁用触控屏。\n\n是否现在以管理员权限安装到固定目录、创建开始菜单入口并开启免 UAC 开机自启？\n安装目录：{}\n\n（安装后可随意移动或删除当前安装包；点「否」将临时以普通权限运行，随时可在托盘「设置」中安装）",
                dir.display()
            ),
        }
    }

    pub fn dialog_uninstall_body(&self, dir: &Path) -> String {
        match current_locale() {
            Locale::En => format!(
                "Uninstall VR Companion?\n\nThis will:\n• Re-enable any disabled touchscreen\n• Remove the startup task and Start Menu shortcut\n• Delete the installed executable in:\n  {}\n\n(Config and log files will be kept, and the app will exit.)",
                dir.display()
            ),
            Locale::ZhCn => format!(
                "确定要卸载 VR Companion 吗？\n\n将执行以下清理：\n• 恢复已禁用的触控屏\n• 删除开机自启计划任务与开始菜单快捷方式\n• 删除安装目录中的程序文件：\n  {}\n\n（配置与日志目录将保留，卸载后程序会退出）",
                dir.display()
            ),
        }
    }
}

static EN: Strings = Strings {
    shortcut_description: "VR Companion — Surface touch guard & QR caster",

    tray_tip_selecting: "VR Companion · Select a QR code on screen",
    tray_tip_casting: "VR Companion · Casting QR code to Surface",
    tray_scan_qr: "Scan Screen QR Code",
    tray_stop_cast: "Stop QR Cast",
    tray_toggle_touch: "Disable touch when screen is off",
    tray_settings: "Settings...",
    tray_exit: "Exit",
    hotkey_conflict_short: "Conflict",

    toast_capture_failed: "Failed to capture screen. Check logs.",
    toast_no_qr_found: "No QR code detected on screen",
    toast_overlay_failed: "Failed to show QR selection overlay",
    toast_encode_failed: "Failed to render QR code",
    toast_wake_failed: "Unable to wake internal Surface screen",
    toast_cast_window_failed: "Failed to open QR display window",

    touch_enabled: "Touchscreen: Active",
    touch_no_device: "Touchscreen: No HID touchscreen detected",
    touch_needs_admin: "Touchscreen: Administrator privileges required",

    dialog_update_title: "Update VR Companion",
    dialog_install_title: "Install VR Companion",
    dialog_uninstall_title: "Uninstall VR Companion",
    dialog_launch_installed_body: "VR Companion is installed. Launch the installed copy as administrator to enable auto touch disable?",
    dialog_relaunch_admin_body: "Running in standard mode. Administrator privileges are required to disable the Surface touchscreen automatically.\n\nRestart as administrator now?\n(Click No to keep using QR scan & cast only.)",

    settings_title: "VR Companion Settings",
    card_hotkey_title: "QR Scan Shortcut",
    card_hotkey_sub: "Scan the active screen for QR codes; press again while casting to stop",
    hotkey_recording_hint: "Press new shortcut (Esc to cancel)...",
    btn_change_hotkey: "Change",
    btn_cancel_recording: "Cancel",
    btn_reset_default: "Default",

    card_touch_title: "Disable touch when Surface screen is off",
    card_touch_sub: "Active in Second Screen Only mode and during temporary QR casting",

    card_language_title: "Language",
    card_language_sub: "Follow Windows display language or pick manually",
    lang_auto: "Auto",
    lang_en: "English",
    lang_zh: "中文",

    card_install_title: "Installation & Privileges",
    perm_admin_installed: "Administrator · UAC-free startup installed",
    perm_admin_portable: "Administrator · Running portable (not installed)",
    perm_user_installed: "Standard user · Installed (relaunch as admin for touch guard)",
    perm_user_portable: "Standard user · Install as admin to enable touch guard",
    install_path_portable: "Location: Portable (not installed)",
    btn_install: "Install (No UAC)",
    btn_relaunch_admin: "Restart as Admin",
    btn_restore_touch: "Restore Touch",
    btn_uninstall: "Uninstall",
    link_open_logs: "Open Logs Folder",

    notice_invalid_hotkey: "Invalid shortcut combination",
    notice_record_modifier_hint: "Use a modifier (Win/Ctrl/Alt/Shift) + letter, digit, or F-key",
    notice_install_failed: "Installation failed. Check logs.",
    notice_uac_cancelled: "Administrator elevation cancelled",
    notice_touch_restored: "Touchscreen restore requested",
};

static ZH_CN: Strings = Strings {
    shortcut_description: "VR Companion — Surface 关屏禁触控与二维码转投",

    tray_tip_selecting: "VR Companion · 请选择屏幕上的二维码",
    tray_tip_casting: "VR Companion · 正在投屏二维码到 Surface",
    tray_scan_qr: "识别屏幕二维码",
    tray_stop_cast: "停止二维码投屏",
    tray_toggle_touch: "关屏时自动禁用触控",
    tray_settings: "设置...",
    tray_exit: "退出",
    hotkey_conflict_short: "快捷键冲突",

    toast_capture_failed: "截屏识别失败，请查看日志",
    toast_no_qr_found: "当前屏幕未识别到二维码",
    toast_overlay_failed: "无法显示二维码选择浮层",
    toast_encode_failed: "二维码重绘失败",
    toast_wake_failed: "无法临时点亮 Surface 内屏，请查看日志",
    toast_cast_window_failed: "无法打开二维码展示窗口",

    touch_enabled: "触控状态：正常启用",
    touch_no_device: "触控状态：未检测到 HID 触控屏",
    touch_needs_admin: "触控状态：需管理员权限才能启停触控",

    dialog_update_title: "VR Companion 更新",
    dialog_install_title: "安装 VR Companion",
    dialog_uninstall_title: "卸载 VR Companion",
    dialog_launch_installed_body: "VR Companion 已安装。是否以管理员权限启动已安装版本以启用关屏自动禁用触控？",
    dialog_relaunch_admin_body: "当前以普通权限启动，Surface 关屏自动禁用触控需要管理员权限。\n\n是否立即以管理员身份重新启动？\n（选择「否」仍可使用二维码识别与转投功能）",

    settings_title: "VR Companion 设置",
    card_hotkey_title: "二维码识别快捷键",
    card_hotkey_sub: "全局唤起全屏识别与选码浮层，投屏中再按一次立即结束",
    hotkey_recording_hint: "请按下新快捷键 (Esc 取消)...",
    btn_change_hotkey: "修改快捷键",
    btn_cancel_recording: "取消录制",
    btn_reset_default: "恢复默认",

    card_touch_title: "Surface 关屏时自动禁用触控",
    card_touch_sub: "仅第二屏幕与临时二维码投屏期间防误触，切回内屏自动恢复",

    card_language_title: "界面语言",
    card_language_sub: "默认跟随 Windows 系统语言，也可手动切换",
    lang_auto: "跟随系统",
    lang_en: "English",
    lang_zh: "中文",

    card_install_title: "安装与管理员权限",
    perm_admin_installed: "管理员权限运行中 · 已安装免 UAC 开机自启",
    perm_admin_portable: "管理员权限运行中 · 当前为便携运行（未安装）",
    perm_user_installed: "标准权限运行中 · 已安装（重启为管理员即可启用关触控）",
    perm_user_portable: "标准权限运行中 · 关屏禁用触控需以管理员安装",
    install_path_portable: "安装位置：未安装（便携运行）",
    btn_install: "安装到本机（免 UAC）",
    btn_relaunch_admin: "以管理员身份重启",
    btn_restore_touch: "立即恢复触控",
    btn_uninstall: "卸载程序",
    link_open_logs: "打开配置与日志目录",

    notice_invalid_hotkey: "无效的快捷键组合",
    notice_record_modifier_hint: "请配合修饰键（Win/Ctrl/Alt/Shift）+ 字母/数字/功能键",
    notice_install_failed: "安装失败，请查看日志",
    notice_uac_cancelled: "已取消管理员提权",
    notice_touch_restored: "已尝试恢复触控屏设备",
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_resolution_switches_cleanly() {
        assert_eq!(resolve_locale(LanguageSetting::En), Locale::En);
        assert_eq!(resolve_locale(LanguageSetting::ZhCn), Locale::ZhCn);

        set_active_language(LanguageSetting::En);
        assert_eq!(tr().tray_exit, "Exit");
        assert_eq!(tr().settings_title, "VR Companion Settings");

        set_active_language(LanguageSetting::ZhCn);
        assert_eq!(tr().tray_exit, "退出");
        assert_eq!(tr().settings_title, "VR Companion 设置");
    }
}

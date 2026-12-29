use crate::config::{LanguageSetting, TrayClickAction};
use std::sync::atomic::{AtomicU8, Ordering};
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

/// Returns the preferred Windows UI font face for `locale` so CJK text never
/// mixes inconsistent system fallback fonts on English Windows installations.
pub fn font_for_locale(locale: Locale) -> &'static str {
    match locale {
        Locale::En => "Segoe UI",
        Locale::ZhCn => "Microsoft YaHei UI",
    }
}

/// Returns the preferred UI font face for the currently active locale.
pub fn ui_font_name() -> &'static str {
    font_for_locale(current_locale())
}

/// Returns the native script font face for a specific `LanguageSetting` entry
/// (so e.g. `"简体中文"` always renders cleanly in `Microsoft YaHei UI` even
/// while the UI is currently displaying English).
pub fn font_for_language_option(setting: LanguageSetting) -> &'static str {
    match setting {
        LanguageSetting::Auto => ui_font_name(),
        LanguageSetting::En => font_for_locale(Locale::En),
        LanguageSetting::ZhCn => font_for_locale(Locale::ZhCn),
    }
}

/// Returns the display label for a `LanguageSetting` option in the Settings
/// language dropdown.
pub fn language_option_label(setting: LanguageSetting) -> &'static str {
    let t = tr();
    match setting {
        LanguageSetting::Auto => t.lang_auto,
        LanguageSetting::En => t.lang_en,
        LanguageSetting::ZhCn => t.lang_zh,
    }
}

/// Returns the display label for a `TrayClickAction` option in the Settings
/// tray default-action dropdown.
pub fn tray_click_action_label(action: TrayClickAction) -> &'static str {
    let t = tr();
    match action {
        TrayClickAction::ScanCode => t.tray_action_scan,
        TrayClickAction::OpenSettings => t.tray_action_settings,
    }
}

pub struct Strings {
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
    pub touch_standby_standard: &'static str,

    // Formal elevation confirmation dialog
    pub dialog_admin_title: &'static str,
    pub dialog_admin_enable_touch: &'static str,
    pub dialog_admin_enable_touch_with_startup: &'static str,
    pub dialog_admin_relaunch_body: &'static str,
    pub dialog_btn_continue: &'static str,
    pub dialog_btn_cancel: &'static str,

    // Settings window
    pub settings_title: &'static str,
    pub section_touch: &'static str,
    pub section_qr: &'static str,
    pub section_general: &'static str,

    pub card_hotkey_title: &'static str,
    pub card_hotkey_sub: &'static str,
    pub hotkey_recording_hint: &'static str,
    pub btn_change_hotkey: &'static str,
    pub btn_cancel_recording: &'static str,
    pub btn_reset_default: &'static str,

    pub card_touch_title: &'static str,
    pub card_touch_sub: &'static str,

    pub card_tray_click_title: &'static str,
    pub card_tray_click_sub: &'static str,
    pub tray_action_scan: &'static str,
    pub tray_action_settings: &'static str,

    pub card_autostart_title: &'static str,
    pub card_autostart_sub: &'static str,

    pub card_language_title: &'static str,
    pub card_language_sub: &'static str,
    pub lang_auto: &'static str,
    pub lang_en: &'static str,
    pub lang_zh: &'static str,

    pub perm_admin: &'static str,
    pub perm_standard: &'static str,
    pub btn_relaunch_admin: &'static str,
    pub btn_restore_touch: &'static str,
    pub btn_open_logs: &'static str,

    // Inline settings notices
    pub notice_invalid_hotkey: &'static str,
    pub notice_record_modifier_hint: &'static str,
    pub notice_autostart_failed: &'static str,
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
}

static EN: Strings = Strings {
    tray_tip_selecting: "VR Companion · Select a code on screen",
    tray_tip_casting: "VR Companion · Casting code to internal screen",
    tray_scan_qr: "Scan Screen Code",
    tray_stop_cast: "Stop Casting",
    tray_toggle_touch: "Disable touch when screen is off",
    tray_settings: "Settings...",
    tray_exit: "Exit",
    hotkey_conflict_short: "Conflict",

    toast_capture_failed: "Failed to capture screen. Check logs.",
    toast_no_qr_found: "No QR or Mini Program code detected on screen",
    toast_overlay_failed: "Failed to show selection overlay",
    toast_encode_failed: "Failed to render QR code",
    toast_wake_failed: "Unable to wake internal screen",
    toast_cast_window_failed: "Failed to open display window",

    touch_enabled: "Touchscreen: Active",
    touch_no_device: "Touchscreen: No HID touchscreen detected",
    touch_needs_admin: "Touchscreen: Administrator privileges required",
    touch_standby_standard: "Touchscreen: Off (enabling requires admin)",

    dialog_admin_title: "Administrator Privileges Required",
    dialog_admin_enable_touch: "Enabling automatic touchscreen disable requires administrator privileges. VR Companion will restart as administrator.",
    dialog_admin_enable_touch_with_startup: "Enabling automatic touchscreen disable requires administrator privileges. VR Companion will restart as administrator and update sign-in startup.",
    dialog_admin_relaunch_body: "Automatic touchscreen disable is enabled and requires administrator privileges. Restart VR Companion as administrator?",
    dialog_btn_continue: "Continue",
    dialog_btn_cancel: "Cancel",

    settings_title: "VR Companion Settings",
    section_touch: "TOUCHSCREEN GUARD",
    section_qr: "CODE CASTING",
    section_general: "GENERAL",

    card_hotkey_title: "Screen Scan Shortcut",
    card_hotkey_sub: "Scan QR & Mini Program codes; press again while casting to stop",
    hotkey_recording_hint: "Press new shortcut (Esc to cancel)...",
    btn_change_hotkey: "Change",
    btn_cancel_recording: "Cancel",
    btn_reset_default: "Default",

    card_touch_title: "Disable touch when internal screen is off",
    card_touch_sub: "Prevent accidental touches in VR mode (requires administrator privileges)",

    card_tray_click_title: "Tray icon left-click",
    card_tray_click_sub: "Default action when clicking the system tray icon",
    tray_action_scan: "Scan Screen Code",
    tray_action_settings: "Open Settings",

    card_autostart_title: "Start at sign-in",
    card_autostart_sub: "Launch VR Companion automatically in the system tray",

    card_language_title: "Language",
    card_language_sub: "Follow Windows display language or pick manually",
    lang_auto: "Auto (System)",
    lang_en: "English",
    lang_zh: "简体中文",

    perm_admin: "Running as administrator",
    perm_standard: "Running in standard mode",
    btn_relaunch_admin: "Restart as Admin",
    btn_restore_touch: "Restore Touch",
    btn_open_logs: "Logs Folder",

    notice_invalid_hotkey: "Invalid shortcut combination",
    notice_record_modifier_hint: "Use Win/Ctrl/Alt/Shift + key",
    notice_autostart_failed: "Failed to update sign-in startup",
    notice_uac_cancelled: "Elevation cancelled",
    notice_touch_restored: "Touchscreen restore requested",
};

static ZH_CN: Strings = Strings {
    tray_tip_selecting: "VR Companion · 请选择屏幕上的二维码",
    tray_tip_casting: "VR Companion · 正在投屏到内置屏幕",
    tray_scan_qr: "识别屏幕二维码",
    tray_stop_cast: "停止投屏",
    tray_toggle_touch: "关屏时自动禁用触控",
    tray_settings: "设置...",
    tray_exit: "退出",
    hotkey_conflict_short: "快捷键冲突",

    toast_capture_failed: "截屏识别失败，请查看日志",
    toast_no_qr_found: "当前屏幕未识别到二维码或小程序码",
    toast_overlay_failed: "无法显示选码浮层",
    toast_encode_failed: "二维码重绘失败",
    toast_wake_failed: "无法临时点亮内置屏幕，请查看日志",
    toast_cast_window_failed: "无法打开展示窗口",

    touch_enabled: "触控状态：正常启用",
    touch_no_device: "触控状态：未检测到 HID 触控屏",
    touch_needs_admin: "触控状态：需管理员权限才能启停触控",
    touch_standby_standard: "触控状态：未开启（开启需管理员权限）",

    dialog_admin_title: "需要管理员权限",
    dialog_admin_enable_touch: "开启「关屏时自动禁用触控」需要管理员权限，程序将以管理员身份重新启动。",
    dialog_admin_enable_touch_with_startup: "开启「关屏时自动禁用触控」需要管理员权限，程序将以管理员身份重新启动并同步更新开机自启。",
    dialog_admin_relaunch_body: "「关屏时自动禁用触控」已开启，需要管理员权限才能生效。是否以管理员身份重新启动？",
    dialog_btn_continue: "继续",
    dialog_btn_cancel: "取消",

    settings_title: "VR Companion 设置",
    section_touch: "触控防误触",
    section_qr: "扫码投屏",
    section_general: "通用",

    card_hotkey_title: "屏幕扫码快捷键",
    card_hotkey_sub: "识别二维码与小程序码，投屏中再按一次立即结束",
    hotkey_recording_hint: "请按下新快捷键 (Esc 取消)...",
    btn_change_hotkey: "修改快捷键",
    btn_cancel_recording: "取消录制",
    btn_reset_default: "恢复默认",

    card_touch_title: "内置屏幕关闭时自动禁用触控",
    card_touch_sub: "仅第二屏幕与投屏期间防误触（开启需管理员权限）",

    card_tray_click_title: "点击托盘图标",
    card_tray_click_sub: "左键点击系统托盘图标时的默认行为",
    tray_action_scan: "识别屏幕二维码",
    tray_action_settings: "打开设置",

    card_autostart_title: "开机自启",
    card_autostart_sub: "登录 Windows 时自动在系统托盘启动",

    card_language_title: "界面语言",
    card_language_sub: "默认跟随 Windows 系统语言，也可手动切换",
    lang_auto: "跟随系统",
    lang_en: "English",
    lang_zh: "简体中文",

    perm_admin: "管理员权限运行中",
    perm_standard: "标准权限运行中",
    btn_relaunch_admin: "以管理员身份重启",
    btn_restore_touch: "恢复触控",
    btn_open_logs: "日志目录",

    notice_invalid_hotkey: "无效的快捷键组合",
    notice_record_modifier_hint: "请使用修饰键 + 字母/数字/功能键",
    notice_autostart_failed: "更新开机自启失败，请查看日志",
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

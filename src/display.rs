use crate::{log_info, log_warn};
use anyhow::{Context, Result, bail};
use std::{
    collections::HashSet,
    mem::size_of,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Devices::Display::{
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE, DISPLAYCONFIG_DEVICE_INFO_HEADER,
            DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
            DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED, DISPLAYCONFIG_PATH_INFO,
            DISPLAYCONFIG_PIXELFORMAT_32BPP, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
            DISPLAYCONFIG_SOURCE_MODE, DISPLAYCONFIG_TARGET_PREFERRED_MODE,
            DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY, DisplayConfigGetDeviceInfo,
            GetDisplayConfigBufferSizes, QDC_ALL_PATHS, QDC_ONLY_ACTIVE_PATHS,
            QUERY_DISPLAY_CONFIG_FLAGS, QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY,
            SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
            SetDisplayConfig,
        },
        Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LPARAM, LUID, POINT, POINTL, RECT},
        Graphics::Gdi::{
            EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY,
            MONITORINFOEXW, MonitorFromPoint,
        },
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::GetCursorPos,
        },
    },
    core::BOOL,
};

const DISPLAYCONFIG_PATH_ACTIVE: u32 = 0x0000_0001;
const DISPLAYCONFIG_PATH_MODE_IDX_INVALID: u32 = 0xFFFF_FFFF;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub fn from_win32(r: RECT) -> Self {
        Self {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    pub fn to_win32(self) -> RECT {
        RECT {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }

    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn center(self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn intersects(self, other: ScreenRect) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }

    pub fn padded_clamped(self, pad_x: i32, pad_y: i32, bounds: ScreenRect) -> ScreenRect {
        ScreenRect {
            left: (self.left - pad_x).max(bounds.left),
            top: (self.top - pad_y).max(bounds.top),
            right: (self.right + pad_x).min(bounds.right),
            bottom: (self.bottom + pad_y).min(bounds.bottom),
        }
    }

    pub fn union(self, other: ScreenRect) -> ScreenRect {
        ScreenRect {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub fn iou(self, other: ScreenRect) -> f32 {
        let inter_l = self.left.max(other.left);
        let inter_t = self.top.max(other.top);
        let inter_r = self.right.min(other.right);
        let inter_b = self.bottom.min(other.bottom);

        let inter_w = (inter_r - inter_l).max(0) as f32;
        let inter_h = (inter_b - inter_t).max(0) as f32;
        let inter_area = inter_w * inter_h;

        if inter_area <= 0.0 {
            return 0.0;
        }

        let a = (self.width() as f32) * (self.height() as f32);
        let b = (other.width() as f32) * (other.height() as f32);
        let union = a + b - inter_area;

        if union <= 0.0 {
            0.0
        } else {
            inter_area / union
        }
    }
}

#[derive(Debug, Clone)]
pub struct MonitorInfo {
    pub gdi_name: String,
    pub rect: ScreenRect,
    pub dpi: u32,
    pub primary: bool,
    pub is_internal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySummary {
    pub has_internal_panel: bool,
    pub internal_active: bool,
    pub external_active_count: usize,
}

impl DisplaySummary {
    /// True when the machine has a built-in panel (Surface) that is currently
    /// disabled while at least one external display (VR glasses) is active.
    pub fn internal_off_external_only(self) -> bool {
        self.has_internal_panel && !self.internal_active && self.external_active_count > 0
    }
}

pub fn is_internal_technology(tech: DISPLAYCONFIG_VIDEO_OUTPUT_TECHNOLOGY) -> bool {
    tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS
        || tech == DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED
}

fn query_config(
    flags: QUERY_DISPLAY_CONFIG_FLAGS,
) -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>)> {
    for _ in 0..5 {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;

        // SAFETY: Output counts are valid pointers.
        let size_err =
            unsafe { GetDisplayConfigBufferSizes(flags, &mut path_count, &mut mode_count) };
        if size_err != ERROR_SUCCESS {
            bail!("GetDisplayConfigBufferSizes failed: {:?}", size_err);
        }

        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];

        // SAFETY: Buffers are allocated to the exact lengths returned above.
        let query_err = unsafe {
            QueryDisplayConfig(
                flags,
                &mut path_count,
                paths.as_mut_ptr(),
                &mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };

        if query_err == ERROR_INSUFFICIENT_BUFFER {
            continue;
        }
        if query_err != ERROR_SUCCESS {
            bail!("QueryDisplayConfig failed: {:?}", query_err);
        }

        paths.truncate(path_count as usize);
        modes.truncate(mode_count as usize);
        return Ok((paths, modes));
    }

    bail!("QueryDisplayConfig kept returning ERROR_INSUFFICIENT_BUFFER")
}

pub fn query_display_summary() -> Result<DisplaySummary> {
    let (all_paths, _) = query_config(QDC_ALL_PATHS)?;
    let (active_paths, _) = query_config(QDC_ONLY_ACTIVE_PATHS)?;

    let has_internal_panel = all_paths.iter().any(|p| {
        is_internal_technology(p.targetInfo.outputTechnology)
            && p.targetInfo.targetAvailable.as_bool()
    }) || active_paths
        .iter()
        .any(|p| is_internal_technology(p.targetInfo.outputTechnology));

    let internal_active = active_paths
        .iter()
        .any(|p| is_internal_technology(p.targetInfo.outputTechnology));

    let external_active_count = active_paths
        .iter()
        .filter(|p| !is_internal_technology(p.targetInfo.outputTechnology))
        .count();

    Ok(DisplaySummary {
        has_internal_panel,
        internal_active,
        external_active_count,
    })
}

fn source_gdi_device_name(adapter_id: LUID, source_id: u32) -> Option<String> {
    let mut info = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
            adapterId: adapter_id,
            id: source_id,
        },
        viewGdiDeviceName: [0; 32],
    };

    // SAFETY: Properly initialized DISPLAYCONFIG_SOURCE_DEVICE_NAME header.
    let rc = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    if rc != 0 {
        return None;
    }

    let len = info
        .viewGdiDeviceName
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.viewGdiDeviceName.len());
    Some(String::from_utf16_lossy(&info.viewGdiDeviceName[..len]))
}

fn target_preferred_mode(
    adapter_id: LUID,
    target_id: u32,
) -> Option<DISPLAYCONFIG_TARGET_PREFERRED_MODE> {
    let mut info = DISPLAYCONFIG_TARGET_PREFERRED_MODE {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_PREFERRED_MODE,
            size: size_of::<DISPLAYCONFIG_TARGET_PREFERRED_MODE>() as u32,
            adapterId: adapter_id,
            id: target_id,
        },
        ..Default::default()
    };

    // SAFETY: Properly initialized DISPLAYCONFIG_TARGET_PREFERRED_MODE header.
    let rc = unsafe { DisplayConfigGetDeviceInfo(&mut info.header) };
    if rc == 0 && info.width > 0 && info.height > 0 {
        Some(info)
    } else {
        None
    }
}

pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let internal_gdi_names: HashSet<String> = query_config(QDC_ONLY_ACTIVE_PATHS)
        .ok()
        .map(|(paths, _)| {
            paths
                .iter()
                .filter(|p| is_internal_technology(p.targetInfo.outputTechnology))
                .filter_map(|p| source_gdi_device_name(p.sourceInfo.adapterId, p.sourceInfo.id))
                .collect()
        })
        .unwrap_or_default();

    struct Collector {
        internal_gdi_names: HashSet<String>,
        monitors: Vec<MonitorInfo>,
    }

    unsafe extern "system" fn enum_proc(
        hmon: HMONITOR,
        _hdc: HDC,
        _rc: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` points to `Collector` alive for the duration of EnumDisplayMonitors.
        let collector = unsafe { &mut *(data.0 as *mut Collector) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;

        // SAFETY: Properly sized MONITORINFOEXW.
        if unsafe { GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _ as *mut _) }.as_bool() {
            let len = mi
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(mi.szDevice.len());
            let gdi_name = String::from_utf16_lossy(&mi.szDevice[..len]);
            let is_internal = collector.internal_gdi_names.contains(&gdi_name);
            let primary = (mi.monitorInfo.dwFlags & 1) != 0;
            let rect = ScreenRect::from_win32(mi.monitorInfo.rcMonitor);
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let dpi =
                if unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }
                    .is_ok()
                    && dpi_x >= 96
                {
                    dpi_x
                } else {
                    96
                };

            collector.monitors.push(MonitorInfo {
                gdi_name,
                rect,
                dpi,
                primary,
                is_internal,
            });
        }

        BOOL(1)
    }

    let mut collector = Collector {
        internal_gdi_names,
        monitors: Vec::new(),
    };

    // SAFETY: Callback and collector pointer stay valid until EnumDisplayMonitors returns.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_proc),
            LPARAM((&mut collector as *mut Collector) as isize),
        );
    }

    collector.monitors
}

pub fn find_internal_monitor() -> Option<MonitorInfo> {
    enumerate_monitors().into_iter().find(|m| m.is_internal)
}

/// Picks the best active VR / source monitor to scan for QR codes:
/// prefers the monitor currently under the cursor if it is external, otherwise
/// any external monitor, falling back to the primary monitor.
pub fn pick_source_monitor() -> Option<MonitorInfo> {
    let monitors = enumerate_monitors();
    if monitors.is_empty() {
        return None;
    }

    let cursor_rect = {
        let mut pt = POINT::default();
        // SAFETY: Read-only cursor and monitor lookup.
        unsafe {
            if GetCursorPos(&mut pt).is_ok() {
                let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTOPRIMARY);
                let mut mi = MONITORINFOEXW::default();
                mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut _ as *mut _).as_bool() {
                    Some(ScreenRect::from_win32(mi.monitorInfo.rcMonitor))
                } else {
                    None
                }
            } else {
                None
            }
        }
    };

    if let Some(rc) = cursor_rect
        && let Some(m) = monitors.iter().find(|m| !m.is_internal && m.rect == rc)
    {
        return Some(m.clone());
    }

    if let Some(m) = monitors.iter().find(|m| !m.is_internal && m.primary) {
        return Some(m.clone());
    }

    if let Some(m) = monitors.iter().find(|m| !m.is_internal) {
        return Some(m.clone());
    }

    if let Some(rc) = cursor_rect
        && let Some(m) = monitors.iter().find(|m| m.rect == rc)
    {
        return Some(m.clone());
    }

    monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.first())
        .cloned()
}

pub struct SavedTopology {
    paths: Vec<DISPLAYCONFIG_PATH_INFO>,
    modes: Vec<DISPLAYCONFIG_MODE_INFO>,
}

/// RAII guard that temporarily enables the inactive built-in Surface panel
/// without saving to Windows' display database and restores the original
/// VR-only topology on drop.
pub struct TemporaryInternalDisplay {
    saved: Option<SavedTopology>,
}

impl TemporaryInternalDisplay {
    pub fn restore(&mut self) {
        let Some(saved) = self.saved.take() else {
            return;
        };

        // Safety guard: if the external VR glasses were unplugged while casting,
        // keep the internal Surface screen active instead of switching back to
        // a non-existent external display.
        if let Ok(summary) = query_display_summary()
            && summary.external_active_count == 0
        {
            log_warn!("External VR display is no longer active; keeping internal display on");
            return;
        }

        log_info!(
            "Restoring original display topology ({} paths, {} modes)",
            saved.paths.len(),
            saved.modes.len()
        );

        // SAFETY: Saved paths and modes came directly from QueryDisplayConfig.
        let rc = unsafe {
            SetDisplayConfig(
                Some(&saved.paths),
                Some(&saved.modes),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        };

        if rc == ERROR_SUCCESS.0 as i32 {
            log_info!("Original VR-only display topology restored cleanly");
            return;
        }

        log_warn!(
            "Exact topology restore returned error {rc}; falling back to SDC_TOPOLOGY_EXTERNAL"
        );

        // SAFETY: Standard Windows topology switch to external-only.
        let fallback_rc =
            unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTERNAL | SDC_APPLY) };
        if fallback_rc != ERROR_SUCCESS.0 as i32 {
            log_warn!("Fallback SDC_TOPOLOGY_EXTERNAL failed with error {fallback_rc}");
        }
    }
}

impl Drop for TemporaryInternalDisplay {
    fn drop(&mut self) {
        self.restore();
    }
}

pub enum CastTarget {
    /// Internal display was inactive and has been woken temporarily; drop the
    /// guard to turn it back off cleanly.
    WokenInternal {
        guard: TemporaryInternalDisplay,
        internal_rect: ScreenRect,
        internal_dpi: u32,
    },
    /// Internal display was already active (e.g. Extended mode); show QR on it
    /// without altering display topology on exit.
    ExistingInternal {
        internal_rect: ScreenRect,
        internal_dpi: u32,
    },
    /// No internal panel detected (e.g. desktop PC testing): caller may show a
    /// floating preview window on the active monitor.
    NoInternalPanel,
}

fn luid_key(luid: LUID) -> (u32, i32) {
    (luid.LowPart, luid.HighPart)
}

/// Ensures the built-in Surface internal display is available for QR casting.
/// When the internal screen is currently off ("Second screen only"), enables it
/// as a secondary display to the right of the VR screen WITHOUT modifying the
/// VR primary monitor position or saving to the Windows display database.
pub fn prepare_internal_display_for_cast() -> Result<CastTarget> {
    let summary = query_display_summary()?;
    log_info!("prepare_internal_display_for_cast: {:?}", summary);

    if !summary.has_internal_panel {
        return Ok(CastTarget::NoInternalPanel);
    }

    if summary.internal_active {
        if let Some(mon) = find_internal_monitor() {
            return Ok(CastTarget::ExistingInternal {
                internal_rect: mon.rect,
                internal_dpi: mon.dpi,
            });
        }
        bail!("internal panel reported active, but no matching GDI monitor found");
    }

    let (active_paths, active_modes) = query_config(QDC_ONLY_ACTIVE_PATHS)?;
    let (all_paths, _) = query_config(QDC_ALL_PATHS)?;

    let used_sources: HashSet<((u32, i32), u32)> = active_paths
        .iter()
        .map(|p| (luid_key(p.sourceInfo.adapterId), p.sourceInfo.id))
        .collect();

    let candidate_path = all_paths
        .iter()
        .find(|p| {
            is_internal_technology(p.targetInfo.outputTechnology)
                && (p.flags & DISPLAYCONFIG_PATH_ACTIVE) == 0
                && p.targetInfo.targetAvailable.as_bool()
                && !used_sources.contains(&(luid_key(p.sourceInfo.adapterId), p.sourceInfo.id))
        })
        .copied()
        .context("no available inactive internal display path found")?;

    let vr_right = active_modes
        .iter()
        .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
        .map(|m| {
            // SAFETY: infoType verified as SOURCE.
            let sm = unsafe { m.Anonymous.sourceMode };
            sm.position.x + sm.width as i32
        })
        .max()
        .unwrap_or(1920);

    let preferred = target_preferred_mode(
        candidate_path.targetInfo.adapterId,
        candidate_path.targetInfo.id,
    );

    let (pref_w, pref_h) = preferred
        .as_ref()
        .map(|p| (p.width, p.height))
        .unwrap_or((1920, 1080));

    let saved = SavedTopology {
        paths: active_paths.clone(),
        modes: active_modes.clone(),
    };

    // Attempt 1: Preserve exact VR active paths/modes at (0,0) and add internal
    // display at (vr_right, 0) with preferred target mode.
    let mut applied = try_apply_internal_wake(
        &active_paths,
        &active_modes,
        candidate_path,
        vr_right,
        pref_w,
        pref_h,
        preferred.as_ref(),
    );

    // Attempt 2: Explicit source position at (vr_right, 0) with auto-selected target mode.
    if !applied {
        applied = try_apply_internal_wake(
            &active_paths,
            &active_modes,
            candidate_path,
            vr_right,
            pref_w,
            pref_h,
            None,
        );
    }

    // Attempt 3: Standard temporary Extend topology (not saved to database).
    if !applied {
        log_warn!("Explicit CCD wake failed; falling back to temporary SDC_TOPOLOGY_EXTEND");
        // SAFETY: Standard Windows Extend topology switch without SDC_SAVE_TO_DATABASE.
        let rc = unsafe { SetDisplayConfig(None, None, SDC_TOPOLOGY_EXTEND | SDC_APPLY) };
        if rc != ERROR_SUCCESS.0 as i32 {
            bail!("SetDisplayConfig failed to wake internal display (code={rc})");
        }
    }

    let mut guard = TemporaryInternalDisplay { saved: Some(saved) };

    // Wait briefly for DWM/GDI to publish the newly enabled internal monitor rect.
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        if let Some(mon) = find_internal_monitor()
            && mon.rect.width() > 0
            && mon.rect.height() > 0
        {
            log_info!(
                "Internal display woken at {:?} dpi={} ({})",
                mon.rect,
                mon.dpi,
                mon.gdi_name
            );
            return Ok(CastTarget::WokenInternal {
                guard,
                internal_rect: mon.rect,
                internal_dpi: mon.dpi,
            });
        }
        thread::sleep(Duration::from_millis(50));
    }

    guard.restore();
    bail!("internal display did not become visible within 2.5s")
}

fn try_apply_internal_wake(
    active_paths: &[DISPLAYCONFIG_PATH_INFO],
    active_modes: &[DISPLAYCONFIG_MODE_INFO],
    mut internal_path: DISPLAYCONFIG_PATH_INFO,
    pos_x: i32,
    width: u32,
    height: u32,
    preferred: Option<&DISPLAYCONFIG_TARGET_PREFERRED_MODE>,
) -> bool {
    let mut next_paths = active_paths.to_vec();
    let mut next_modes = active_modes.to_vec();

    let src_idx = next_modes.len() as u32;
    let mut src_mode = DISPLAYCONFIG_MODE_INFO {
        infoType: DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE,
        id: internal_path.sourceInfo.id,
        adapterId: internal_path.sourceInfo.adapterId,
        ..Default::default()
    };
    src_mode.Anonymous.sourceMode = DISPLAYCONFIG_SOURCE_MODE {
        width,
        height,
        pixelFormat: DISPLAYCONFIG_PIXELFORMAT_32BPP,
        position: POINTL { x: pos_x, y: 0 },
    };
    next_modes.push(src_mode);

    let tgt_idx = if let Some(pref) = preferred {
        let idx = next_modes.len() as u32;
        let mut tgt_mode = DISPLAYCONFIG_MODE_INFO {
            infoType: DISPLAYCONFIG_MODE_INFO_TYPE_TARGET,
            id: internal_path.targetInfo.id,
            adapterId: internal_path.targetInfo.adapterId,
            ..Default::default()
        };
        tgt_mode.Anonymous.targetMode = pref.targetMode;
        next_modes.push(tgt_mode);
        idx
    } else {
        DISPLAYCONFIG_PATH_MODE_IDX_INVALID
    };

    internal_path.flags |= DISPLAYCONFIG_PATH_ACTIVE;
    internal_path.sourceInfo.Anonymous.modeInfoIdx = src_idx;
    internal_path.targetInfo.Anonymous.modeInfoIdx = tgt_idx;
    next_paths.push(internal_path);

    // Never pass SDC_SAVE_TO_DATABASE so Windows never persists this temporary state.
    // SAFETY: Constructed paths and mode indices are in-bounds.
    let rc = unsafe {
        SetDisplayConfig(
            Some(&next_paths),
            Some(&next_modes),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
        )
    };

    if rc == ERROR_SUCCESS.0 as i32 {
        log_info!(
            "Woke internal display via explicit CCD at ({pos_x}, 0) {width}x{height} (preferred_target={})",
            preferred.is_some()
        );
        true
    } else {
        log_warn!(
            "Explicit CCD wake (preferred_target={}) returned code {rc}",
            preferred.is_some()
        );
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_rect_iou_and_padding() {
        let a = ScreenRect {
            left: 100,
            top: 100,
            right: 200,
            bottom: 200,
        };
        let b = ScreenRect {
            left: 150,
            top: 100,
            right: 250,
            bottom: 200,
        };
        assert!((a.iou(a) - 1.0).abs() < 1e-5);
        assert!((a.iou(b) - (5000.0 / 15000.0)).abs() < 1e-4);

        let bounds = ScreenRect {
            left: 0,
            top: 0,
            right: 220,
            bottom: 220,
        };
        let padded = a.padded_clamped(50, 50, bounds);
        assert_eq!(
            padded,
            ScreenRect {
                left: 50,
                top: 50,
                right: 220,
                bottom: 220,
            }
        );
    }

    #[test]
    fn display_summary_triggers_only_when_internal_off_and_external_active() {
        assert!(
            DisplaySummary {
                has_internal_panel: true,
                internal_active: false,
                external_active_count: 1,
            }
            .internal_off_external_only()
        );

        assert!(
            !DisplaySummary {
                has_internal_panel: true,
                internal_active: true,
                external_active_count: 1,
            }
            .internal_off_external_only()
        );

        assert!(
            !DisplaySummary {
                has_internal_panel: false,
                internal_active: false,
                external_active_count: 2,
            }
            .internal_off_external_only()
        );
    }
}

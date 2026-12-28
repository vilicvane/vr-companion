use crate::{
    config::{PersistedState, load_state, save_state},
    elevation::wide,
    log_info, log_warn,
};
use std::{
    collections::BTreeSet,
    mem::{offset_of, size_of},
};
use windows::{
    Win32::{
        Devices::{
            DeviceAndDriverInstallation::{
                CM_Disable_DevNode, CM_Enable_DevNode, CM_LOCATE_DEVNODE_NORMAL,
                CM_LOCATE_DEVNODE_PHANTOM, CM_Locate_DevNodeW, CR_ACCESS_DENIED, CR_SUCCESS,
                DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA,
                SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA, SetupDiDestroyDeviceInfoList,
                SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW,
                SetupDiGetDeviceInterfaceDetailW,
            },
            HumanInterfaceDevice::{
                HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetHidGuid,
                HidD_GetPreparsedData, HidP_GetCaps, PHIDP_PREPARSED_DATA,
            },
        },
        Foundation::{CloseHandle, ERROR_NO_MORE_ITEMS, GetLastError},
        Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        },
    },
    core::PCWSTR,
};

const HID_USAGE_PAGE_DIGITIZER: u16 = 0x0D;
const HID_USAGE_TOUCH_SCREEN: u16 = 0x04;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TouchStatus {
    Enabled,
    DisabledByUs(usize),
    NoTouchscreen,
    NeedsElevation,
    Error(String),
}

impl TouchStatus {
    pub fn label(&self) -> String {
        let t = crate::i18n::tr();
        match self {
            Self::Enabled => t.touch_enabled.into(),
            Self::DisabledByUs(n) => t.touch_disabled_by_us(*n),
            Self::NoTouchscreen => t.touch_no_device.into(),
            Self::NeedsElevation => t.touch_needs_admin.into(),
            Self::Error(msg) => t.touch_error(msg),
        }
    }
}

pub struct TouchController {
    disabled_instances: BTreeSet<String>,
    status: TouchStatus,
}

impl TouchController {
    pub fn new() -> Self {
        let persisted = load_state();
        let disabled_instances: BTreeSet<String> =
            persisted.disabled_touch_instances.into_iter().collect();

        if !disabled_instances.is_empty() {
            log_info!(
                "Loaded {} previously disabled touch device(s) from persisted state",
                disabled_instances.len()
            );
        }

        Self {
            disabled_instances,
            status: TouchStatus::Enabled,
        }
    }

    pub fn status(&self) -> &TouchStatus {
        &self.status
    }

    /// Reconciles hardware touchscreen state with desired policy:
    /// - `should_disable`: true when auto-disable is enabled AND internal display
    ///   is logically off (including while temporarily woken for QR casting).
    pub fn reconcile(&mut self, should_disable: bool) -> &TouchStatus {
        if should_disable {
            self.ensure_disabled();
        } else {
            self.ensure_enabled();
        }
        &self.status
    }

    pub fn force_restore_all(&mut self) {
        self.ensure_enabled();
    }

    fn persist(&self) {
        let state = PersistedState {
            disabled_touch_instances: self.disabled_instances.iter().cloned().collect(),
        };
        if let Err(err) = save_state(&state) {
            log_warn!("Failed to persist touch state: {err:#}");
        }
    }

    fn ensure_disabled(&mut self) {
        let live_nodes = enumerate_hid_touchscreen_instances();
        if live_nodes.is_empty() {
            if !self.disabled_instances.is_empty() {
                self.status = TouchStatus::DisabledByUs(self.disabled_instances.len());
            } else {
                self.status = TouchStatus::NoTouchscreen;
            }
            return;
        }

        // Persist target IDs before disabling so crash recovery always knows
        // which exact devnodes to re-enable.
        for id in &live_nodes {
            self.disabled_instances.insert(id.clone());
        }
        self.persist();

        let mut any_access_denied = false;
        let mut last_err: Option<String> = None;
        let mut disabled_count = 0usize;

        for id in &live_nodes {
            match disable_devnode(id) {
                Ok(()) => {
                    log_info!("Disabled HID touchscreen devnode: {id}");
                    disabled_count += 1;
                }
                Err(DevNodeError::AccessDenied) => {
                    any_access_denied = true;
                }
                Err(DevNodeError::ConfigRet(cr)) => {
                    log_warn!("CM_Disable_DevNode({id}) returned CR={cr}");
                    last_err = Some(format!("CR={cr}"));
                }
            }
        }

        if any_access_denied && disabled_count == 0 {
            self.disabled_instances.clear();
            self.persist();
            self.status = TouchStatus::NeedsElevation;
        } else if !self.disabled_instances.is_empty() && last_err.is_none() {
            self.status = TouchStatus::DisabledByUs(self.disabled_instances.len());
        } else if let Some(msg) = last_err {
            self.status = TouchStatus::Error(msg);
        } else {
            self.status = TouchStatus::DisabledByUs(self.disabled_instances.len());
        }
    }

    fn ensure_enabled(&mut self) {
        if self.disabled_instances.is_empty() {
            let live = enumerate_hid_touchscreen_instances();
            self.status = if live.is_empty() {
                TouchStatus::NoTouchscreen
            } else {
                TouchStatus::Enabled
            };
            return;
        }

        let ids: Vec<String> = self.disabled_instances.iter().cloned().collect();
        let mut still_disabled = BTreeSet::new();
        let mut any_access_denied = false;
        let mut last_err: Option<String> = None;

        for id in ids {
            match enable_devnode(&id) {
                Ok(()) => {
                    log_info!("Re-enabled HID touchscreen devnode: {id}");
                }
                Err(DevNodeError::AccessDenied) => {
                    any_access_denied = true;
                    still_disabled.insert(id);
                }
                Err(DevNodeError::ConfigRet(cr)) => {
                    log_warn!("CM_Enable_DevNode({id}) returned CR={cr}");
                    last_err = Some(format!("CR={cr}"));
                    still_disabled.insert(id);
                }
            }
        }

        self.disabled_instances = still_disabled;
        self.persist();

        if any_access_denied {
            self.status = TouchStatus::NeedsElevation;
        } else if let Some(msg) = last_err {
            self.status = TouchStatus::Error(msg);
        } else {
            self.status = TouchStatus::Enabled;
        }
    }
}

impl Drop for TouchController {
    fn drop(&mut self) {
        self.force_restore_all();
    }
}

enum DevNodeError {
    AccessDenied,
    ConfigRet(u32),
}

fn disable_devnode(instance_id: &str) -> Result<(), DevNodeError> {
    let wide_id = wide(instance_id);
    let mut devinst = 0u32;

    // SAFETY: Read-only locate by null-terminated instance ID.
    let locate = unsafe {
        CM_Locate_DevNodeW(
            &mut devinst,
            PCWSTR(wide_id.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if locate != CR_SUCCESS {
        return Err(DevNodeError::ConfigRet(locate.0));
    }

    // SAFETY: Disables only the matched HID finger touchscreen devnode.
    let rc = unsafe { CM_Disable_DevNode(devinst, 0) };
    if rc == CR_SUCCESS {
        Ok(())
    } else if rc == CR_ACCESS_DENIED {
        Err(DevNodeError::AccessDenied)
    } else {
        Err(DevNodeError::ConfigRet(rc.0))
    }
}

fn enable_devnode(instance_id: &str) -> Result<(), DevNodeError> {
    let wide_id = wide(instance_id);
    let mut devinst = 0u32;

    // Disabled devnodes can still be located via NORMAL or PHANTOM flags.
    // SAFETY: Read-only locate by null-terminated instance ID.
    let mut locate = unsafe {
        CM_Locate_DevNodeW(
            &mut devinst,
            PCWSTR(wide_id.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    if locate != CR_SUCCESS {
        // SAFETY: Retry with phantom flag for stopped/disabled nodes.
        locate = unsafe {
            CM_Locate_DevNodeW(
                &mut devinst,
                PCWSTR(wide_id.as_ptr()),
                CM_LOCATE_DEVNODE_PHANTOM,
            )
        };
    }
    if locate != CR_SUCCESS {
        // Device no longer exists (e.g. hardware removed); treat as restored.
        log_warn!(
            "CM_Locate_DevNodeW({instance_id}) returned CR={}; ignoring stale node",
            locate.0
        );
        return Ok(());
    }

    // SAFETY: Re-enables the previously disabled HID touchscreen devnode.
    let rc = unsafe { CM_Enable_DevNode(devinst, 0) };
    if rc == CR_SUCCESS {
        Ok(())
    } else if rc == CR_ACCESS_DENIED {
        Err(DevNodeError::AccessDenied)
    } else {
        Err(DevNodeError::ConfigRet(rc.0))
    }
}

/// Discovers active HID finger touchscreen DeviceInstanceIds strictly matching
/// Digitizers (UsagePage=0x0D) / Touch Screen (Usage=0x04), leaving pen/stylus
/// (0x02) and precision touchpads (0x05) untouched.
pub fn enumerate_hid_touchscreen_instances() -> Vec<String> {
    let mut results = BTreeSet::new();

    // SAFETY: Standard SetupAPI enumeration of present HID interfaces.
    unsafe {
        let hid_guid = HidD_GetHidGuid();
        let Ok(dev_info) = SetupDiGetClassDevsW(
            Some(&hid_guid),
            PCWSTR::null(),
            None,
            DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
        ) else {
            return Vec::new();
        };

        let mut index = 0u32;
        loop {
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };

            if SetupDiEnumDeviceInterfaces(dev_info, None, &hid_guid, index, &mut iface_data)
                .is_err()
            {
                if GetLastError() == ERROR_NO_MORE_ITEMS {
                    break;
                }
                break;
            }
            index += 1;

            let mut required_size = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                None,
                0,
                Some(&mut required_size),
                None,
            );
            if required_size < size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32 {
                continue;
            }

            // Allocate u32-aligned backing storage for SP_DEVICE_INTERFACE_DETAIL_DATA_W.
            let words = (required_size as usize).div_ceil(size_of::<u32>());
            let mut buf = vec![0u32; words];
            let detail_ptr = buf.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;

            let mut dev_data = SP_DEVINFO_DATA {
                cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
                ..Default::default()
            };

            if SetupDiGetDeviceInterfaceDetailW(
                dev_info,
                &iface_data,
                Some(detail_ptr),
                required_size,
                None,
                Some(&mut dev_data),
            )
            .is_err()
            {
                continue;
            }

            let path_offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
            let path_ptr = (buf.as_ptr().cast::<u8>()).add(path_offset).cast::<u16>();

            if !is_hid_touchscreen_path(PCWSTR(path_ptr)) {
                continue;
            }

            let mut id_len = 0u32;
            let _ = SetupDiGetDeviceInstanceIdW(dev_info, &dev_data, None, Some(&mut id_len));
            if id_len == 0 {
                continue;
            }

            let mut id_buf = vec![0u16; id_len as usize];
            if SetupDiGetDeviceInstanceIdW(dev_info, &dev_data, Some(&mut id_buf), None).is_ok() {
                let end = id_buf.iter().position(|&c| c == 0).unwrap_or(id_buf.len());
                let instance_id = String::from_utf16_lossy(&id_buf[..end]);
                if !instance_id.is_empty() {
                    results.insert(instance_id);
                }
            }
        }

        let _ = SetupDiDestroyDeviceInfoList(dev_info);
    }

    results.into_iter().collect()
}

unsafe fn is_hid_touchscreen_path(path: PCWSTR) -> bool {
    // Open with desired_access = 0 (metadata query only) so exclusive system
    // HID collections like touchscreens still open cleanly.
    // SAFETY: Caller passes valid null-terminated Win32 device interface path.
    let Ok(handle) = (unsafe {
        CreateFileW(
            path,
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
    }) else {
        return false;
    };

    let mut preparsed = PHIDP_PREPARSED_DATA(0);
    let mut is_touch = false;

    // SAFETY: `handle` is an open HID handle; preparsed data is freed before CloseHandle.
    unsafe {
        if HidD_GetPreparsedData(handle, &mut preparsed) {
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(preparsed, &mut caps) == HIDP_STATUS_SUCCESS {
                is_touch = caps.UsagePage == HID_USAGE_PAGE_DIGITIZER
                    && caps.Usage == HID_USAGE_TOUCH_SCREEN;
            }
            let _ = HidD_FreePreparsedData(preparsed);
        }
        let _ = CloseHandle(handle);
    }

    is_touch
}

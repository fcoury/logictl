use std::{
    error::Error,
    ffi::CString,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use futures_timer::Delay;
use hidapi::{DeviceInfo, HidApi, HidDevice};
use hidpp::channel::{HidppChannel, RawHidChannel};

pub const LOGITECH_VID: u16 = 0x046d;
pub const POWERPLAY_PID: u16 = 0xc53a;
pub const HIDPP_USAGE_PAGE: u16 = 0xff00;

/// Describes an enumerated Logitech HID interface.
#[derive(Debug, Clone)]
pub struct HidInterfaceSummary {
    pub path: CString,
    pub path_str: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub usage_page: u16,
    pub usage: u16,
    pub interface_number: i32,
    pub manufacturer: String,
    pub product: String,
    pub serial: String,
}

impl From<&DeviceInfo> for HidInterfaceSummary {
    fn from(info: &DeviceInfo) -> Self {
        let path = info.path().to_owned();
        let path_str = info.path().to_string_lossy().into_owned();
        Self {
            path,
            path_str,
            vendor_id: info.vendor_id(),
            product_id: info.product_id(),
            usage_page: info.usage_page(),
            usage: info.usage(),
            interface_number: info.interface_number(),
            manufacturer: info.manufacturer_string().unwrap_or("").to_string(),
            product: info.product_string().unwrap_or("").to_string(),
            serial: info.serial_number().unwrap_or("").to_string(),
        }
    }
}

pub fn list_logitech_interfaces(api: &HidApi) -> Vec<HidInterfaceSummary> {
    api.device_list()
        .filter(|d| d.vendor_id() == LOGITECH_VID)
        .map(HidInterfaceSummary::from)
        .collect()
}

/// A `RawHidChannel` backed by `hidapi::HidDevice`.
///
/// Uses short-timeout polling reads so `HidppChannel`'s drop signal cleanly
/// cancels the reader thread without hanging on a blocking IOKit read.
pub struct HidapiRawChannel {
    device: Mutex<HidDevice>,
    vendor_id: u16,
    product_id: u16,
    supports_short: bool,
    supports_long: bool,
    connected: AtomicBool,
}

// `HidDevice` is protected by a `Mutex` and only accessed while locked.
unsafe impl Sync for HidapiRawChannel {}

impl HidapiRawChannel {
    pub fn open(api: &HidApi, info: &HidInterfaceSummary) -> Result<Self> {
        let device = api.open_path(info.path.as_c_str()).with_context(|| {
            format!(
                "failed to open HID interface {:04x}:{:04x} usage_page=0x{:04x} usage=0x{:04x} ({})",
                info.vendor_id, info.product_id, info.usage_page, info.usage, info.path_str
            )
        })?;

        // On macOS, Logitech receivers expose separate top-level collections for
        // short (usage 0x0001) and long (usage 0x0002) HID++ reports, or a
        // combined collection that supports both.
        let supports_short = info.usage == 0x0001 || info.usage == 0x0002;
        let supports_long = info.usage == 0x0002 || info.usage == 0x0001;

        Ok(Self {
            device: Mutex::new(device),
            vendor_id: info.vendor_id,
            product_id: info.product_id,
            supports_short,
            supports_long,
            connected: AtomicBool::new(true),
        })
    }
}

#[async_trait]
impl RawHidChannel for HidapiRawChannel {
    fn vendor_id(&self) -> u16 {
        self.vendor_id
    }

    fn product_id(&self) -> u16 {
        self.product_id
    }

    async fn write_report(&self, src: &[u8]) -> Result<usize, Box<dyn Error + Sync + Send>> {
        let dev = self
            .device
            .lock()
            .map_err(|_| anyhow!("HID device mutex poisoned"))?;
        match dev.write(src) {
            Ok(n) => Ok(n),
            Err(e) => {
                self.connected.store(false, Ordering::Relaxed);
                Err(Box::new(e))
            }
        }
    }

    async fn read_report(&self, buf: &mut [u8]) -> Result<usize, Box<dyn Error + Sync + Send>> {
        loop {
            let result = {
                let dev = self
                    .device
                    .lock()
                    .map_err(|_| anyhow!("HID device mutex poisoned"))?;
                dev.read_timeout(buf, 10)
            };

            match result {
                Ok(n) if n > 0 => return Ok(n),
                Ok(_) => {
                    // Yield so HidppChannel's close signal can preempt the read loop.
                    Delay::new(Duration::from_millis(2)).await;
                }
                Err(e) => {
                    self.connected.store(false, Ordering::Relaxed);
                    return Err(Box::new(e));
                }
            }
        }
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    fn supports_short_long_hidpp(&self) -> Option<(bool, bool)> {
        Some((self.supports_short, self.supports_long))
    }

    async fn get_report_descriptor(
        &self,
        buf: &mut [u8],
    ) -> Result<usize, Box<dyn Error + Sync + Send>> {
        let dev = self
            .device
            .lock()
            .map_err(|_| anyhow!("HID device mutex poisoned"))?;
        let n = dev.get_report_descriptor(buf)?;
        Ok(n)
    }
}

/// Opens the best HID++ channel for a given Logitech PID (preferring long-report
/// usage `0x0002` on vendor usage page `0xFF00`).
pub async fn open_hidpp_channel_for_pid(api: &HidApi, pid: u16) -> Result<Arc<HidppChannel>> {
    let mut candidates: Vec<_> = list_logitech_interfaces(api)
        .into_iter()
        .filter(|i| i.product_id == pid && i.usage_page == HIDPP_USAGE_PAGE)
        .collect();

    // Prefer usage 0x0002 (long HID++ reports, 20 bytes), then 0x0001.
    candidates.sort_by_key(|i| match i.usage {
        0x0002 => 0,
        0x0001 => 1,
        _ => 2,
    });

    if candidates.is_empty() {
        return Err(anyhow!(
            "No HID++ (usage_page 0xFF00) interface found for Logitech PID 0x{:04x}",
            pid
        ));
    }

    let mut last_err = None;
    for candidate in &candidates {
        match HidapiRawChannel::open(api, candidate) {
            Ok(raw) => match HidppChannel::from_raw_channel(raw).await {
                Ok(chan) => return Ok(Arc::new(chan)),
                Err(e) => last_err = Some(anyhow!("HidppChannel init failed: {e}")),
            },
            Err(e) => last_err = Some(e),
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow!("Failed to open HID++ channel for PID 0x{:04x}", pid)))
}

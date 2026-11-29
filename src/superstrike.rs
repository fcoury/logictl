use std::{num::NonZeroU8, sync::Arc};

use anyhow::{Context, Result, anyhow, bail};
use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        device_type_and_name::DeviceTypeAndNameFeature,
        extended_dpi::ExtendedDpiFeature,
        extended_report_rate::{ConnectionType, ExtendedReportRate, ExtendedReportRateFeature},
        onboard_profiles::{OnboardMode, OnboardProfilesFeature, OnboardProfilesInfo},
        unified_battery::UnifiedBatteryFeature,
    },
    nibble::U4,
    protocol::v20,
};

use crate::config::{HitsConfig, MouseButtonsConfig, MouseConfig};

pub const FEATURE_ANALOG_BUTTONS: u16 = 0x1b0c;
pub const FEATURE_ONBOARD_PROFILES: u16 = 0x8100;

/// HID++ `0x8100` write & active-resolution function IDs.
const FN_MEMORY_ADDR_WRITE: u8 = 6;
const FN_MEMORY_WRITE: u8 = 7;
const FN_MEMORY_WRITE_END: u8 = 8;
const FN_GET_ACTIVE_RESOLUTION: u8 = 11;
const FN_SET_ACTIVE_RESOLUTION: u8 = 12;

/// HID++ `0x1B0C` (Analog Buttons / HITS) function IDs.
const FN_1B0C_SET_CONFIG: u8 = 1;
const FN_1B0C_GET_CONFIG: u8 = 2;

/// Profile Format 8 (PRO X2 SUPERSTRIKE, 255-byte sector) field offsets.
const FMT8_WIRED_RATE_OFF: usize = 0x00;
const FMT8_WIRELESS_RATE_OFF: usize = 0x01;
const FMT8_DEFAULT_DPI_IDX_OFF: usize = 0x02;
const FMT8_SHIFT_DPI_IDX_OFF: usize = 0x03;
const FMT8_DPI_TABLE_OFF: usize = 0x04; // 5 entries × 5 bytes: [dpi_x_lo, dpi_x_hi, dpi_y_lo, dpi_y_hi, lod]
const FMT8_HITS_LEFT_OFF: usize = 0x26; // 3 bytes: [ap<<2, (rt<<2)|rt_en, haptics<<2]
const FMT8_HITS_RIGHT_OFF: usize = 0x29; // 3 bytes: [ap<<2, (rt<<2)|rt_en, haptics<<2]
const FMT8_BUTTONS_OFF: usize = 0x30; // 5 buttons × 4 bytes each
const FMT8_CRC_OFF: usize = 253; // 2-byte big-endian CRC-16/CCITT-FALSE over [0..253]

#[derive(Debug, Clone)]
pub struct HitsButtonState {
    pub actuation_point: u8,
    pub rapid_trigger_enabled: bool,
    pub rapid_trigger: u8,
    pub click_haptics: u8,
}

#[derive(Debug, Clone)]
pub struct MouseStatus {
    pub device_index: u8,
    pub name: String,
    pub battery_percent: Option<u8>,
    pub battery_status: Option<String>,
    pub dpi_x: Option<u16>,
    pub dpi_y: Option<u16>,
    pub lod: Option<String>,
    pub wired_rate: Option<String>,
    pub wireless_rate: Option<String>,
    pub onboard_mode: Option<OnboardMode>,
    pub current_profile: Option<u8>,
    pub active_dpi_slot: Option<u8>,
    pub profile_format: Option<u8>,
    pub hits_left: Option<HitsButtonState>,
    pub hits_right: Option<HitsButtonState>,
}

/// Finds the first mouse on the receiver supporting `0x8100` (or `0x2202`).
pub async fn find_mouse(chan: Arc<HidppChannel>) -> Result<(Device, Vec<(u8, u16)>)> {
    for dev_idx in 1..=6u8 {
        let mut dev = match Device::new(chan.clone(), dev_idx).await {
            Ok(d) => d,
            Err(_) => continue,
        };
        let features = dev.enumerate_features().await?.unwrap_or_default();
        let table: Vec<(u8, u16)> = features
            .iter()
            .enumerate()
            .map(|(i, f)| ((i + 1) as u8, f.id))
            .collect();

        let has_obp = table.iter().any(|&(_, id)| id == FEATURE_ONBOARD_PROFILES);
        let has_dpi = dev.get_feature::<ExtendedDpiFeature>().is_some();
        if has_obp || has_dpi {
            return Ok((dev, table));
        }
    }
    Err(anyhow!(
        "No compatible Logitech wireless mouse found on POWERPLAY receiver (is the mouse switched on and awake?)"
    ))
}

fn feature_slot(table: &[(u8, u16)], feature_id: u16) -> Option<u8> {
    table
        .iter()
        .find_map(|&(slot, id)| (id == feature_id).then_some(slot))
}

async fn send_v20_long(
    chan: &HidppChannel,
    device_index: u8,
    feature_index: u8,
    function_id: u8,
    payload: [u8; 16],
) -> Result<[u8; 16]> {
    let header = v20::MessageHeader {
        device_index,
        feature_index,
        function_id: U4::from_lo(function_id),
        software_id: U4::from_lo(0x0a),
    };
    let reply = chan
        .send_v20(v20::Message::Long(header, payload))
        .await
        .with_context(|| {
            format!(
                "HID++2.0 call failed (dev=0x{device_index:02x}, feat_idx={feature_index}, fn={function_id})"
            )
        })?;
    Ok(reply.extend_payload())
}

async fn send_v20_short(
    chan: &HidppChannel,
    device_index: u8,
    feature_index: u8,
    function_id: u8,
    payload: [u8; 3],
) -> Result<[u8; 16]> {
    let header = v20::MessageHeader {
        device_index,
        feature_index,
        function_id: U4::from_lo(function_id),
        software_id: U4::from_lo(0x0a),
    };
    let reply = chan
        .send_v20(v20::Message::Short(header, payload))
        .await
        .with_context(|| {
            format!(
                "HID++2.0 call failed (dev=0x{device_index:02x}, feat_idx={feature_index}, fn={function_id})"
            )
        })?;
    Ok(reply.extend_payload())
}

pub async fn get_hits_button(
    chan: &HidppChannel,
    device_index: u8,
    feat_idx: u8,
    button_id: u8,
) -> Result<HitsButtonState> {
    let resp = send_v20_short(chan, device_index, feat_idx, FN_1B0C_GET_CONFIG, [button_id & 0x0f, 0, 0]).await?;
    Ok(HitsButtonState {
        actuation_point: resp[1] >> 2,
        rapid_trigger_enabled: (resp[2] & 0x01) != 0,
        rapid_trigger: resp[2] >> 2,
        click_haptics: resp[3] >> 2,
    })
}

pub async fn set_hits_button(
    chan: &HidppChannel,
    device_index: u8,
    feat_idx: u8,
    button_id: u8,
    cfg: &HitsConfig,
) -> Result<()> {
    let [b_ap, b_rt, b_hap] = encode_hits_triplet(cfg)?;
    let mut args = [0u8; 16];
    args[0] = button_id & 0x0f;
    args[1] = b_ap;
    args[2] = b_rt;
    args[3] = b_hap;
    send_v20_long(chan, device_index, feat_idx, FN_1B0C_SET_CONFIG, args).await?;
    Ok(())
}

pub async fn get_status(chan: Arc<HidppChannel>) -> Result<MouseStatus> {
    let (dev, table) = find_mouse(chan.clone()).await?;
    let name = if let Some(dtn) = dev.get_feature::<DeviceTypeAndNameFeature>() {
        dtn.get_whole_device_name()
            .await
            .unwrap_or_else(|_| "Logitech Mouse".into())
    } else {
        "Logitech Mouse".into()
    };

    let (battery_percent, battery_status) =
        if let Some(batt) = dev.get_feature::<UnifiedBatteryFeature>() {
            match batt.get_battery_info().await {
                Ok(b) => (Some(b.charging_percentage), Some(format!("{:?}", b.status))),
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

    let (dpi_x, dpi_y, lod) = if let Some(dpi) = dev.get_feature::<ExtendedDpiFeature>() {
        match dpi.get_sensor_dpi_parameters(0).await {
            Ok(p) => (Some(p.dpi_x), Some(p.dpi_y), Some(format!("{:?}", p.lod))),
            Err(_) => (None, None, None),
        }
    } else {
        (None, None, None)
    };

    let (wired_rate, wireless_rate) =
        if let Some(rr) = dev.get_feature::<ExtendedReportRateFeature>() {
            let wired = rr
                .get_report_rate(ConnectionType::Wired)
                .await
                .ok()
                .map(|r| format!("{:?}", r));
            let wireless = rr
                .get_report_rate(ConnectionType::GamingWireless)
                .await
                .ok()
                .map(|r| format!("{:?}", r));
            (wired, wireless)
        } else {
            (None, None)
        };

    let (onboard_mode, current_profile, active_dpi_slot, profile_format) =
        if let Some(obp) = dev.get_feature::<OnboardProfilesFeature>() {
            let info = obp.get_info().await.ok();
            let mode = obp.get_mode().await.ok();
            let cur = obp.get_current_profile().await.ok().flatten().map(|n| n.get());
            let active_res = if let Some(slot) = feature_slot(&table, FEATURE_ONBOARD_PROFILES) {
                send_v20_short(&chan, dev.device_index, slot, FN_GET_ACTIVE_RESOLUTION, [0, 0, 0])
                    .await
                    .ok()
                    .map(|p| p[0] + 1)
            } else {
                None
            };
            (mode, cur, active_res, info.map(|i| i.profile_format))
        } else {
            (None, None, None, None)
        };

    let (hits_left, hits_right) = if let Some(slot) = feature_slot(&table, FEATURE_ANALOG_BUTTONS) {
        let l = get_hits_button(&chan, dev.device_index, slot, 0).await.ok();
        let r = get_hits_button(&chan, dev.device_index, slot, 1).await.ok();
        (l, r)
    } else {
        (None, None)
    };

    Ok(MouseStatus {
        device_index: dev.device_index,
        name,
        battery_percent,
        battery_status,
        dpi_x,
        dpi_y,
        lod,
        wired_rate,
        wireless_rate,
        onboard_mode,
        current_profile,
        active_dpi_slot,
        profile_format,
        hits_left,
        hits_right,
    })
}

/// Reads an entire `sector_size`-byte sector safely (adjusting the final read offset
/// so we never read past `sector_size`).
pub async fn read_sector(
    obp: &OnboardProfilesFeature,
    info: &OnboardProfilesInfo,
    sector: u16,
) -> Result<Vec<u8>> {
    let len = usize::from(info.sector_size);
    if len < 16 {
        bail!("unexpected onboard sector size: {len}");
    }
    let mut bytes = vec![0u8; len];
    let mut off = 0usize;
    while off < len {
        let read_off = if off + 16 > len { len - 16 } else { off };
        let chunk = obp
            .read_memory(sector, read_off as u16)
            .await
            .with_context(|| format!("failed to read sector 0x{sector:04x} offset {read_off}"))?;
        bytes[read_off..read_off + 16].copy_from_slice(&chunk);
        if read_off + 16 >= len {
            break;
        }
        off += 16;
    }
    Ok(bytes)
}

/// Writes an entire sector via HID++ `0x8100` (`BeginWrite`, `WriteData` × N, `EndWrite`).
pub async fn write_sector(
    chan: &HidppChannel,
    device_index: u8,
    obp_feat_idx: u8,
    sector: u16,
    data: &[u8],
) -> Result<()> {
    let count = u16::try_from(data.len()).context("sector data too large")?;
    let [sec_hi, sec_lo] = sector.to_be_bytes();
    let [cnt_hi, cnt_lo] = count.to_be_bytes();

    // fn 6: memoryAddrWrite(sector, offset=0, count)
    let mut begin_args = [0u8; 16];
    begin_args[0..6].copy_from_slice(&[sec_hi, sec_lo, 0x00, 0x00, cnt_hi, cnt_lo]);
    send_v20_long(
        chan,
        device_index,
        obp_feat_idx,
        FN_MEMORY_ADDR_WRITE,
        begin_args,
    )
    .await
    .with_context(|| format!("0x8100 BeginWrite failed for sector 0x{sector:04x}"))?;

    // fn 7: memoryWrite(16-byte chunks)
    for (idx, chunk) in data.chunks(16).enumerate() {
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        send_v20_long(chan, device_index, obp_feat_idx, FN_MEMORY_WRITE, block)
            .await
            .with_context(|| {
                format!("0x8100 WriteData failed for sector 0x{sector:04x} chunk {idx}")
            })?;
    }

    // fn 8: memoryWriteEnd()
    send_v20_short(
        chan,
        device_index,
        obp_feat_idx,
        FN_MEMORY_WRITE_END,
        [0, 0, 0],
    )
    .await
    .with_context(|| format!("0x8100 EndWrite failed for sector 0x{sector:04x}"))?;

    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub struct MouseApplyOutcome {
    pub flash_written: bool,
    pub mode_updated: bool,
    pub dpi_slot_updated: bool,
}

/// Applies the full mouse configuration with zero redundant flash wear:
/// 1. Reads current onboard sector for `profile_slot` (preserving unknown/factory bytes).
/// 2. Patches a copy with DPI table, default/shift DPI index, polling rates, buttons, HITS, and CRC-16.
/// 3. Flashes the sector ONLY if the patched bytes differ from flash (with read-back verification).
/// 4. Ensures the profile slot is enabled in directory sector `0x0000` if needed.
/// 5. Ensures Onboard Memory Mode (or Host Mode) and active DPI stage match config.
pub async fn apply_config(
    chan: Arc<HidppChannel>,
    cfg: &MouseConfig,
) -> Result<MouseApplyOutcome> {
    let (dev, table) = find_mouse(chan.clone()).await?;
    let obp = dev
        .get_feature::<OnboardProfilesFeature>()
        .ok_or_else(|| anyhow!("Mouse does not expose OnboardProfiles (0x8100)"))?;
    let obp_slot = feature_slot(&table, FEATURE_ONBOARD_PROFILES)
        .ok_or_else(|| anyhow!("Could not locate feature slot for 0x8100"))?;

    let info = obp
        .get_info()
        .await
        .context("failed to read 0x8100 OnboardProfiles info")?;

    if info.profile_format != 8 {
        bail!(
            "Unsupported onboard profile format {} (this writer is verified for PRO X2 SUPERSTRIKE Format 8)",
            info.profile_format
        );
    }
    if info.sector_size != 255 {
        bail!(
            "Unexpected onboard sector size {} (expected 255)",
            info.sector_size
        );
    }
    if cfg.profile_slot == 0 || cfg.profile_slot > info.profile_count {
        bail!(
            "Invalid profile_slot {} (device supports 1..={})",
            cfg.profile_slot,
            info.profile_count
        );
    }

    let sector = u16::from(cfg.profile_slot);
    let current_bytes = read_sector(&obp, &info, sector).await?;
    let mut desired_bytes = current_bytes.clone();
    patch_format8_profile(&mut desired_bytes, cfg)?;

    let mut flash_written = false;
    if desired_bytes != current_bytes {
        // Write the updated profile sector and verify read-back byte-for-byte
        write_sector(&chan, dev.device_index, obp_slot, sector, &desired_bytes).await?;
        let verify = read_sector(&obp, &info, sector).await?;
        if verify != desired_bytes {
            bail!("Onboard profile read-back verification failed for sector 0x{sector:04x}");
        }
        flash_written = true;
    }

    // Ensure the target profile slot is marked enabled in user directory sector 0x0000
    let dir = obp.read_directory(&info).await?;
    let slot_enabled = dir
        .iter()
        .any(|e| e.index.get() == cfg.profile_slot && e.enabled);
    if !slot_enabled {
        let mut dir_bytes = read_sector(&obp, &info, 0x0000).await?;
        let entry_off = usize::from(cfg.profile_slot - 1) * 4;
        dir_bytes[entry_off] = (sector >> 8) as u8;
        dir_bytes[entry_off + 1] = (sector & 0xff) as u8;
        dir_bytes[entry_off + 2] = 0x01; // enabled
        dir_bytes[entry_off + 3] = 0xff;
        let crc = crc16_ccitt(&dir_bytes[..FMT8_CRC_OFF]);
        dir_bytes[FMT8_CRC_OFF..FMT8_CRC_OFF + 2].copy_from_slice(&crc.to_be_bytes());
        write_sector(&chan, dev.device_index, obp_slot, 0x0000, &dir_bytes).await?;
        flash_written = true;
    }

    let current_mode = obp.get_mode().await.ok();
    let current_profile = obp.get_current_profile().await.ok().flatten().map(|n| n.get());
    let mut mode_updated = false;
    let mut dpi_slot_updated = false;

    if cfg.onboard_mode {
        if flash_written || current_mode != Some(OnboardMode::Onboard) {
            obp.set_mode(OnboardMode::Onboard)
                .await
                .context("failed to enable Onboard Memory Mode")?;
            mode_updated = true;
        }
        if flash_written || mode_updated || current_profile != Some(cfg.profile_slot) {
            if let Some(slot_nz) = NonZeroU8::new(cfg.profile_slot) {
                obp.set_current_profile(slot_nz).await.with_context(|| {
                    format!("failed to activate onboard profile {}", cfg.profile_slot)
                })?;
                mode_updated = true;
            }
        }
        // Verify active DPI index in onboard mode and update only if needed.
        let target_dpi_idx = cfg.active_dpi_index - 1;
        let current_dpi_idx =
            send_v20_short(&chan, dev.device_index, obp_slot, FN_GET_ACTIVE_RESOLUTION, [0, 0, 0])
                .await
                .ok()
                .map(|p| p[0]);
        if flash_written || mode_updated || current_dpi_idx != Some(target_dpi_idx) {
            send_v20_short(
                &chan,
                dev.device_index,
                obp_slot,
                FN_SET_ACTIVE_RESOLUTION,
                [target_dpi_idx, 0, 0],
            )
            .await
            .with_context(|| {
                format!("failed to set active onboard DPI index to {target_dpi_idx}")
            })?;
            dpi_slot_updated = true;
        }
    } else {
        if current_mode != Some(OnboardMode::Host) {
            obp.set_mode(OnboardMode::Host)
                .await
                .context("failed to set Host Mode")?;
            mode_updated = true;
        }
        if let Some(hits) = &cfg.hits {
            if let Some(hits_slot) = feature_slot(&table, FEATURE_ANALOG_BUTTONS) {
                set_hits_button(&chan, dev.device_index, hits_slot, 0, hits).await?;
                set_hits_button(&chan, dev.device_index, hits_slot, 1, hits).await?;
            }
        }
    }

    Ok(MouseApplyOutcome {
        flash_written,
        mode_updated,
        dpi_slot_updated,
    })
}

pub async fn set_onboard_mode(
    chan: Arc<HidppChannel>,
    enabled: bool,
    profile_slot: Option<u8>,
) -> Result<()> {
    let (dev, _) = find_mouse(chan).await?;
    let obp = dev
        .get_feature::<OnboardProfilesFeature>()
        .ok_or_else(|| anyhow!("Mouse does not expose OnboardProfiles (0x8100)"))?;
    obp.set_mode(if enabled {
        OnboardMode::Onboard
    } else {
        OnboardMode::Host
    })
    .await?;
    if enabled {
        if let Some(slot) = profile_slot.and_then(NonZeroU8::new) {
            obp.set_current_profile(slot).await?;
        }
    }
    Ok(())
}

pub async fn set_hits_live(chan: Arc<HidppChannel>, hits: &HitsConfig) -> Result<()> {
    let (dev, table) = find_mouse(chan.clone()).await?;
    let slot = feature_slot(&table, FEATURE_ANALOG_BUTTONS)
        .ok_or_else(|| anyhow!("Mouse does not expose HITS Analog Buttons (0x1B0C)"))?;
    set_hits_button(&chan, dev.device_index, slot, 0, hits).await?;
    set_hits_button(&chan, dev.device_index, slot, 1, hits).await?;
    Ok(())
}

/// Patches a 255-byte Profile Format 8 buffer in place and recomputes its CRC-16/CCITT-FALSE.
pub fn patch_format8_profile(buf: &mut [u8], cfg: &MouseConfig) -> Result<()> {
    if buf.len() != 255 {
        bail!("Expected 255-byte Format 8 profile buffer, got {}", buf.len());
    }
    if cfg.dpi_levels.is_empty() || cfg.dpi_levels.len() > 5 {
        bail!("dpi_levels must contain 1..=5 entries");
    }
    if cfg.active_dpi_index == 0 || usize::from(cfg.active_dpi_index) > cfg.dpi_levels.len() {
        bail!(
            "active_dpi_index {} out of range 1..={}",
            cfg.active_dpi_index,
            cfg.dpi_levels.len()
        );
    }
    if cfg.shift_dpi_index == 0 || usize::from(cfg.shift_dpi_index) > cfg.dpi_levels.len() {
        bail!(
            "shift_dpi_index {} out of range 1..={}",
            cfg.shift_dpi_index,
            cfg.dpi_levels.len()
        );
    }
    if !(1..=3).contains(&cfg.lod) {
        bail!("lod must be 1 (Low), 2 (Medium), or 3 (High)");
    }

    let wireless_code = polling_rate_to_code(cfg.polling_rate_hz)?;
    let wired_code = polling_rate_to_code(cfg.wired_polling_rate_hz.unwrap_or(cfg.polling_rate_hz))?;

    buf[FMT8_WIRED_RATE_OFF] = wired_code;
    buf[FMT8_WIRELESS_RATE_OFF] = wireless_code;
    buf[FMT8_DEFAULT_DPI_IDX_OFF] = cfg.active_dpi_index - 1;
    buf[FMT8_SHIFT_DPI_IDX_OFF] = cfg.shift_dpi_index - 1;

    for slot in 0..5usize {
        let off = FMT8_DPI_TABLE_OFF + slot * 5;
        if let Some(&dpi) = cfg.dpi_levels.get(slot) {
            if !(100..=44000).contains(&dpi) {
                bail!("DPI {dpi} out of supported range 100..=44000");
            }
            let le = dpi.to_le_bytes();
            buf[off] = le[0];
            buf[off + 1] = le[1];
            buf[off + 2] = le[0];
            buf[off + 3] = le[1];
            buf[off + 4] = cfg.lod;
        } else {
            buf[off..off + 5].fill(0);
        }
    }

    if let Some(hits) = &cfg.hits {
        let triplet = encode_hits_triplet(hits)?;
        buf[FMT8_HITS_LEFT_OFF..FMT8_HITS_LEFT_OFF + 3].copy_from_slice(&triplet);
        buf[FMT8_HITS_RIGHT_OFF..FMT8_HITS_RIGHT_OFF + 3].copy_from_slice(&triplet);
    }

    write_buttons_fmt8(buf, &cfg.buttons)?;

    let crc = crc16_ccitt(&buf[..FMT8_CRC_OFF]);
    buf[FMT8_CRC_OFF..FMT8_CRC_OFF + 2].copy_from_slice(&crc.to_be_bytes());
    Ok(())
}

fn write_buttons_fmt8(buf: &mut [u8], buttons: &MouseButtonsConfig) -> Result<()> {
    let specs = [&buttons.g1, &buttons.g2, &buttons.g3, &buttons.g4, &buttons.g5];
    for (idx, spec) in specs.iter().enumerate() {
        let encoded = encode_button_action(spec)
            .with_context(|| format!("invalid button binding for g{}", idx + 1))?;
        let off = FMT8_BUTTONS_OFF + idx * 4;
        buf[off..off + 4].copy_from_slice(&encoded);
    }
    Ok(())
}

pub fn encode_hits_triplet(hits: &HitsConfig) -> Result<[u8; 3]> {
    if !(1..=10).contains(&hits.actuation_point) {
        bail!("actuation_point must be 1..=10 (got {})", hits.actuation_point);
    }
    if hits.click_haptics > 6 {
        bail!("click_haptics must be 0..=6 (got {})", hits.click_haptics);
    }
    if !(1..=5).contains(&hits.rapid_trigger) {
        bail!("rapid_trigger must be 1..=5 (got {})", hits.rapid_trigger);
    }
    Ok([
        hits.actuation_point << 2,
        (hits.rapid_trigger << 2) | u8::from(hits.rapid_trigger_enabled),
        hits.click_haptics << 2,
    ])
}

pub fn polling_rate_to_code(hz: u16) -> Result<u8> {
    let rate = match hz {
        125 => ExtendedReportRate::Hz125,
        250 => ExtendedReportRate::Hz250,
        500 => ExtendedReportRate::Hz500,
        1000 => ExtendedReportRate::Hz1000,
        2000 => ExtendedReportRate::Hz2000,
        4000 => ExtendedReportRate::Hz4000,
        8000 => ExtendedReportRate::Hz8000,
        _ => bail!(
            "Unsupported polling rate {hz} Hz (supported: 125, 250, 500, 1000, 2000, 4000, 8000)"
        ),
    };
    Ok(u8::from(rate))
}

/// Encodes a human-readable button binding into Logitech's 4-byte onboard MacroHeader format.
pub fn encode_button_action(spec: &str) -> Result<[u8; 4]> {
    let norm = spec.trim().to_ascii_lowercase();
    if let Some(raw_hex) = norm.strip_prefix("raw:") {
        if raw_hex.len() != 8 {
            bail!("raw button hex must be 8 hex chars (4 bytes), got {raw_hex:?}");
        }
        let mut out = [0u8; 4];
        for i in 0..4 {
            out[i] = u8::from_str_radix(&raw_hex[i * 2..i * 2 + 2], 16)
                .with_context(|| format!("invalid hex byte in {spec:?}"))?;
        }
        return Ok(out);
    }

    match norm.as_str() {
        // Standard HID mouse buttons: [0x80, 0x01, mask_hi, mask_lo]
        "left_click" | "primary" | "button1" => Ok([0x80, 0x01, 0x00, 0x01]),
        "right_click" | "secondary" | "button2" => Ok([0x80, 0x01, 0x00, 0x02]),
        "middle_click" | "middle" | "button3" => Ok([0x80, 0x01, 0x00, 0x04]),
        "back" | "button4" => Ok([0x80, 0x01, 0x00, 0x08]),
        "forward" | "button5" => Ok([0x80, 0x01, 0x00, 0x10]),

        // HID Consumer Control (Media) usages: [0x80, 0x03, usage_hi, usage_lo]
        "volume_up" => Ok([0x80, 0x03, 0x00, 0xe9]),
        "volume_down" => Ok([0x80, 0x03, 0x00, 0xea]),
        "mute" => Ok([0x80, 0x03, 0x00, 0xe2]),
        "play_pause" => Ok([0x80, 0x03, 0x00, 0xcd]),
        "stop" => Ok([0x80, 0x03, 0x00, 0xb7]),
        "next_track" => Ok([0x80, 0x03, 0x00, 0xb5]),
        "prev_track" | "previous_track" => Ok([0x80, 0x03, 0x00, 0xb6]),

        // Logitech special onboard actions: [0x90, action_id, 0x00, 0x00]
        "dpi_down" => Ok([0x90, 0x01, 0x00, 0x00]),
        "dpi_up" => Ok([0x90, 0x02, 0x00, 0x00]),
        "dpi_cycle" => Ok([0x90, 0x03, 0x00, 0x00]),
        "dpi_shift" => Ok([0x90, 0x04, 0x00, 0x00]),
        "profile_cycle" => Ok([0x90, 0x06, 0x00, 0x00]),
        "g_shift" => Ok([0x90, 0x07, 0x00, 0x00]),

        "disabled" | "none" => Ok([0x00, 0x00, 0x00, 0x00]),
        _ => bail!("Unknown button binding {spec:?}"),
    }
}

/// Computes Logitech's CRC-16/CCITT-FALSE checksum (poly 0x1021, init 0xFFFF).
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xffff;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn factory_sector_1_crc_matches() {
        // Real factory bytes dumped from PRO X2 SUPERSTRIKE sector 0x0001
        let mut s = [0xffu8; 255];
        s[0x00..0x10].copy_from_slice(&[
            0x03, 0x03, 0x00, 0x00, 0x20, 0x03, 0x20, 0x03, 0x02, 0xb0, 0x04, 0xb0, 0x04, 0x02,
            0x40, 0x06,
        ]);
        s[0x10..0x20].copy_from_slice(&[
            0x40, 0x06, 0x02, 0x60, 0x09, 0x60, 0x09, 0x02, 0x80, 0x0c, 0x80, 0x0c, 0x02, 0x00,
            0x00, 0x00,
        ]);
        s[0x20..0x30].copy_from_slice(&[
            0x00, 0xff, 0x00, 0xff, 0xff, 0xff, 0x14, 0x08, 0x0c, 0x14, 0x08, 0x0c, 0x3c, 0x00,
            0x2c, 0x01,
        ]);
        s[0x30..0x44].copy_from_slice(&[
            0x80, 0x01, 0x00, 0x01, 0x80, 0x01, 0x00, 0x02, 0x80, 0x01, 0x00, 0x04, 0x80, 0x01,
            0x00, 0x08, 0x80, 0x01, 0x00, 0x10,
        ]);
        s[0xd0..0xe0].copy_from_slice(&[
            0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f, 0x40, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00,
            0x00, 0x00,
        ]);
        s[0xe0..0xf0].copy_from_slice(&[
            0x00, 0x1f, 0x40, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f, 0x40,
            0x32, 0x00,
        ]);
        s[0xf0..0xff].copy_from_slice(&[
            0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1f, 0x40, 0x32, 0x00, 0x00, 0x03, 0x2a,
            0x38,
        ]);

        assert_eq!(crc16_ccitt(&s[..253]), 0x2a38);

        // Patching with default Config should change active DPI index -> 4 (3200 DPI)
        // and G4/G5 -> Volume Down / Volume Up while keeping HITS = [0x14, 0x08, 0x0c].
        let cfg = Config::default().mouse.unwrap();
        patch_format8_profile(&mut s, &cfg).unwrap();
        assert_eq!(s[FMT8_DEFAULT_DPI_IDX_OFF], 4);
        assert_eq!(&s[FMT8_HITS_LEFT_OFF..FMT8_HITS_LEFT_OFF + 3], &[0x14, 0x08, 0x0c]);
        assert_eq!(&s[FMT8_BUTTONS_OFF + 12..FMT8_BUTTONS_OFF + 16], &[0x80, 0x03, 0x00, 0xea]);
        assert_eq!(&s[FMT8_BUTTONS_OFF + 16..FMT8_BUTTONS_OFF + 20], &[0x80, 0x03, 0x00, 0xe9]);
        let expected_crc = crc16_ccitt(&s[..253]).to_be_bytes();
        assert_eq!(&s[253..255], &expected_crc);
    }
}

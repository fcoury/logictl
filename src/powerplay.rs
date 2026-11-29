use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::color_led_effects::{
        ColorLedEffectsFeature, ColorLedEffectsV1Feature, EffectId, Persistence, SwControl,
        ZONE_EFFECT_PARAM_COUNT,
    },
};

use crate::config::{PowerplayConfig, parse_rgb_hex};

/// Device index of the POWERPLAY charging mat companion chip on PID 0xc53a.
pub const POWERPLAY_DEV_IDX: u8 = 0x07;

#[derive(Debug, Clone)]
pub struct PowerplayStatus {
    pub current_color: String,
    pub sw_control: Option<String>,
}

pub async fn open_powerplay(chan: Arc<HidppChannel>) -> Result<Device> {
    let mut dev = Device::new(chan, POWERPLAY_DEV_IDX)
        .await
        .context("POWERPLAY companion chip (idx 0x07) not found on receiver")?;
    dev.enumerate_features()
        .await
        .context("failed to enumerate POWERPLAY HID++ features")?;
    Ok(dev)
}

pub async fn get_status(chan: Arc<HidppChannel>) -> Result<PowerplayStatus> {
    let dev = open_powerplay(chan).await?;
    let led = dev
        .get_feature::<ColorLedEffectsFeature>()
        .ok_or_else(|| anyhow!("POWERPLAY does not expose ColorLedEffects (0x8070)"))?;

    let cur = led
        .get_current_color(0)
        .await
        .context("failed to read POWERPLAY LED color")?;
    let sw_control = if let Some(v1) = dev.get_feature::<ColorLedEffectsV1Feature>() {
        v1.get_sw_control().await.ok().map(|s| format!("{:?}", s.control))
    } else {
        None
    };

    Ok(PowerplayStatus {
        current_color: format!("#{:02x}{:02x}{:02x}", cur.red, cur.green, cur.blue),
        sw_control,
    })
}

pub async fn set_led_color(
    chan: Arc<HidppChannel>,
    color_spec: &str,
    persist_nv: bool,
) -> Result<()> {
    let rgb = parse_rgb_hex(color_spec)?;
    let dev = open_powerplay(chan).await?;

    let led = dev
        .get_feature::<ColorLedEffectsFeature>()
        .ok_or_else(|| anyhow!("POWERPLAY does not expose ColorLedEffects (0x8070)"))?;

    // Ensure firmware owns the LED so the configured effect stays active without host software.
    if let Some(v1) = dev.get_feature::<ColorLedEffectsV1Feature>() {
        let _ = v1.set_sw_control(SwControl::Firmware, false).await;
    }

    let zone_info = led
        .get_zone_info(0)
        .await
        .context("failed to query POWERPLAY LED zone 0")?;

    let target_effect_id = if rgb.is_some() {
        EffectId::FixedColor
    } else {
        EffectId::Disabled
    };

    // Locate the zone_effect_index matching FixedColor or Disabled.
    let mut effect_idx = None;
    for idx in 0..zone_info.effects_number {
        if let Ok(ei) = led.get_zone_effect_info(0, idx).await {
            if ei.effect_id == target_effect_id {
                effect_idx = Some(idx);
                break;
            }
        }
    }
    let effect_idx = effect_idx.ok_or_else(|| {
        anyhow!(
            "POWERPLAY zone 0 does not advertise {:?} effect",
            target_effect_id
        )
    })?;

    let mut params = [0u8; ZONE_EFFECT_PARAM_COUNT];
    if let Some((r, g, b)) = rgb {
        params[0] = r;
        params[1] = g;
        params[2] = b;
    }

    // Try NonVolatile if requested and supported; fall back cleanly to Volatile
    // if the device rejects NV persistence on this zone.
    if persist_nv {
        if led
            .set_zone_effect(0, effect_idx, params, Persistence::VolatileAndNonVolatile)
            .await
            .is_ok()
        {
            return Ok(());
        }
    }

    led.set_zone_effect(0, effect_idx, params, Persistence::Volatile)
        .await
        .context("failed to apply POWERPLAY LED effect")?;

    Ok(())
}

pub async fn apply_config(chan: Arc<HidppChannel>, cfg: &PowerplayConfig) -> Result<bool> {
    let target_rgb = parse_rgb_hex(&cfg.led_color)?;
    let dev = open_powerplay(chan.clone()).await?;
    let led = dev
        .get_feature::<ColorLedEffectsFeature>()
        .ok_or_else(|| anyhow!("POWERPLAY does not expose ColorLedEffects (0x8070)"))?;

    let is_firmware = if let Some(v1) = dev.get_feature::<ColorLedEffectsV1Feature>() {
        v1.get_sw_control()
            .await
            .ok()
            .is_some_and(|s| s.control == SwControl::Firmware)
    } else {
        true
    };

    if is_firmware {
        if let Ok(cur) = led.get_current_color(0).await {
            let expected = target_rgb.unwrap_or((0, 0, 0));
            if (cur.red, cur.green, cur.blue) == expected {
                return Ok(false);
            }
        }
    }

    set_led_color(chan, &cfg.led_color, cfg.persist_nv).await?;
    Ok(true)
}

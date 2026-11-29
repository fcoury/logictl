use anyhow::{Context, Result, anyhow};
use litra::Litra;

use crate::config::LitraGlowConfig;

#[derive(Debug, Clone)]
pub struct LitraStatus {
    pub device_type: String,
    pub serial: Option<String>,
    pub is_on: bool,
    pub brightness_lumens: u16,
    pub brightness_percent: u8,
    pub min_lumens: u16,
    pub max_lumens: u16,
    pub temperature_k: u16,
}

pub fn get_status() -> Result<Vec<LitraStatus>> {
    let context = Litra::new().context("failed to initialize Litra HID context")?;
    let mut results = Vec::new();

    for dev_info in context.get_connected_devices() {
        let handle = dev_info
            .open(&context)
            .context("failed to open Litra device")?;
        let is_on = handle.is_on().context("failed to query Litra power")?;
        let brightness_lumens = handle
            .brightness_in_lumen()
            .context("failed to query Litra brightness")?;
        let min_lumens = handle.minimum_brightness_in_lumen();
        let max_lumens = handle.maximum_brightness_in_lumen();
        let temperature_k = handle
            .temperature_in_kelvin()
            .context("failed to query Litra temperature")?;

        let brightness_percent = if max_lumens > min_lumens {
            let clamped = brightness_lumens.clamp(min_lumens, max_lumens);
            let pct = ((clamped - min_lumens) as f32 / (max_lumens - min_lumens) as f32) * 100.0;
            pct.round() as u8
        } else {
            0
        };

        results.push(LitraStatus {
            device_type: format!("{}", dev_info.device_type()),
            serial: handle.serial_number().ok().flatten(),
            is_on,
            brightness_lumens,
            brightness_percent,
            min_lumens,
            max_lumens,
            temperature_k,
        });
    }

    Ok(results)
}

pub fn set_power(on: bool) -> Result<()> {
    let context = Litra::new().context("failed to initialize Litra HID context")?;
    let mut found = false;
    for dev_info in context.get_connected_devices() {
        found = true;
        let handle = dev_info
            .open(&context)
            .context("failed to open Litra device")?;
        handle
            .set_on(on)
            .context("failed to set Litra power state")?;
    }
    if !found {
        return Err(anyhow!("No Litra device connected"));
    }
    Ok(())
}

pub fn toggle_power() -> Result<bool> {
    let context = Litra::new().context("failed to initialize Litra HID context")?;
    let mut new_state = None;
    for dev_info in context.get_connected_devices() {
        let handle = dev_info
            .open(&context)
            .context("failed to open Litra device")?;
        let currently_on = handle.is_on().context("failed to query Litra power")?;
        let next = !currently_on;
        handle
            .set_on(next)
            .context("failed to toggle Litra power state")?;
        new_state = Some(next);
    }
    new_state.ok_or_else(|| anyhow!("No Litra device connected"))
}

pub fn set_light(
    brightness_lumens: Option<u16>,
    brightness_percent: Option<u8>,
    temperature_k: Option<u16>,
    power: Option<bool>,
) -> Result<()> {
    let context = Litra::new().context("failed to initialize Litra HID context")?;
    let mut found = false;
    for dev_info in context.get_connected_devices() {
        found = true;
        let handle = dev_info
            .open(&context)
            .context("failed to open Litra device")?;

        let min = handle.minimum_brightness_in_lumen();
        let max = handle.maximum_brightness_in_lumen();

        if let Some(lm) = brightness_lumens {
            let clamped = lm.clamp(min, max);
            handle
                .set_brightness_in_lumen(clamped)
                .with_context(|| format!("failed to set Litra brightness to {clamped} lm"))?;
        } else if let Some(pct) = brightness_percent {
            let clamped_pct = pct.min(100);
            let lumens =
                min + ((f32::from(clamped_pct) / 100.0) * f32::from(max - min)).round() as u16;
            handle.set_brightness_in_lumen(lumens).with_context(|| {
                format!("failed to set Litra brightness to {clamped_pct}% ({lumens} lm)")
            })?;
        }

        if let Some(temp) = temperature_k {
            handle
                .set_temperature_in_kelvin(temp)
                .with_context(|| format!("failed to set Litra temperature to {temp}K"))?;
        }

        if let Some(on) = power {
            handle
                .set_on(on)
                .context("failed to set Litra power state")?;
        }
    }
    if !found {
        return Err(anyhow!("No Litra device connected"));
    }
    Ok(())
}

pub fn apply_config(cfg: &LitraGlowConfig) -> Result<()> {
    set_light(
        cfg.brightness_lumens,
        cfg.brightness_percent,
        Some(cfg.temperature_k),
        cfg.power,
    )
}

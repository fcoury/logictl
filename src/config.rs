use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub powerplay: Option<PowerplayConfig>,
    #[serde(default)]
    pub mouse: Option<MouseConfig>,
    #[serde(default)]
    pub litra_glow: Option<LitraGlowConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerplayConfig {
    /// Hex RGB string like "#00265d", or "off" to disable the logo LED.
    pub led_color: String,
    /// Attempt to persist the effect in non-volatile memory if supported.
    #[serde(default = "default_true")]
    pub persist_nv: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MouseConfig {
    /// Whether to switch the mouse into hardware Onboard Memory Mode.
    #[serde(default = "default_true")]
    pub onboard_mode: bool,
    /// 1-based profile slot to program and activate (1..=5).
    #[serde(default = "default_one")]
    pub profile_slot: u8,
    /// Wired & wireless polling rate in Hz (125, 250, 500, 1000, 2000, 4000, 8000).
    #[serde(default = "default_1000")]
    pub polling_rate_hz: u16,
    /// Optional separate wired polling rate (defaults to `polling_rate_hz`).
    #[serde(default)]
    pub wired_polling_rate_hz: Option<u16>,
    /// 1-based active/default DPI index into `dpi_levels` (1..=5).
    pub active_dpi_index: u8,
    /// 1-based DPI shift index into `dpi_levels` (1..=5).
    #[serde(default = "default_one")]
    pub shift_dpi_index: u8,
    /// Up to 5 DPI stages (e.g. [800, 1200, 1600, 2400, 3200]).
    pub dpi_levels: Vec<u16>,
    /// Lift-off distance: 1 = Low, 2 = Medium, 3 = High.
    #[serde(default = "default_two")]
    pub lod: u8,
    /// Button bindings for G1..G5.
    #[serde(default)]
    pub buttons: MouseButtonsConfig,
    /// PRO X2 SUPERSTRIKE HITS analog trigger & haptics config.
    #[serde(default)]
    pub hits: Option<HitsConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MouseButtonsConfig {
    #[serde(default = "default_g1")]
    pub g1: String,
    #[serde(default = "default_g2")]
    pub g2: String,
    #[serde(default = "default_g3")]
    pub g3: String,
    #[serde(default = "default_g4")]
    pub g4: String,
    #[serde(default = "default_g5")]
    pub g5: String,
}

impl Default for MouseButtonsConfig {
    fn default() -> Self {
        Self {
            g1: default_g1(),
            g2: default_g2(),
            g3: default_g3(),
            g4: default_g4(),
            g5: default_g5(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct HitsConfig {
    /// Actuation point level (1..=10, default 5).
    pub actuation_point: u8,
    /// Click haptics intensity level (0..=6, default 3).
    pub click_haptics: u8,
    /// Rapid trigger level (1..=5, default 2).
    pub rapid_trigger: u8,
    /// Whether rapid trigger is enabled (default false).
    #[serde(default)]
    pub rapid_trigger_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LitraGlowConfig {
    /// Brightness in lumens (Litra Glow supports 20..=250). Takes precedence over percentage.
    #[serde(default)]
    pub brightness_lumens: Option<u16>,
    /// Brightness percentage (0..=100), used if `brightness_lumens` is omitted.
    #[serde(default)]
    pub brightness_percent: Option<u8>,
    /// Color temperature in Kelvin (2700..=6500 in steps of 100).
    pub temperature_k: u16,
    /// Optional power state to enforce on `apply` (None = leave power as-is).
    #[serde(default)]
    pub power: Option<bool>,
}

fn default_true() -> bool {
    true
}
fn default_one() -> u8 {
    1
}
fn default_two() -> u8 {
    2
}
fn default_1000() -> u16 {
    1000
}
fn default_g1() -> String {
    "left_click".into()
}
fn default_g2() -> String {
    "right_click".into()
}
fn default_g3() -> String {
    "middle_click".into()
}
fn default_g4() -> String {
    "volume_down".into()
}
fn default_g5() -> String {
    "volume_up".into()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            powerplay: Some(PowerplayConfig {
                led_color: "#00265d".into(),
                persist_nv: true,
            }),
            mouse: Some(MouseConfig {
                onboard_mode: true,
                profile_slot: 1,
                polling_rate_hz: 1000,
                wired_polling_rate_hz: None,
                active_dpi_index: 5,
                shift_dpi_index: 1,
                dpi_levels: vec![800, 1200, 1600, 2400, 3200],
                lod: 2,
                buttons: MouseButtonsConfig::default(),
                hits: Some(HitsConfig {
                    actuation_point: 5,
                    click_haptics: 3,
                    rapid_trigger: 2,
                    rapid_trigger_enabled: false,
                }),
            }),
            litra_glow: Some(LitraGlowConfig {
                brightness_lumens: Some(20),
                brightness_percent: None,
                temperature_k: 5000,
                power: None,
            }),
        }
    }
}

pub fn default_config_path() -> Result<PathBuf> {
    let base = dirs::home_dir().ok_or_else(|| anyhow!("Could not determine home directory"))?;
    Ok(base.join(".config").join("logictl").join("config.toml"))
}

pub fn load_config(path: Option<&Path>) -> Result<(PathBuf, Config)> {
    let resolved = match path {
        Some(p) => p.to_path_buf(),
        None => default_config_path()?,
    };
    let text = std::fs::read_to_string(&resolved).with_context(|| {
        format!(
            "Failed to read config at {} (run `logictl init-config` to generate one)",
            resolved.display()
        )
    })?;
    let cfg: Config = toml::from_str(&text)
        .with_context(|| format!("Failed to parse TOML config at {}", resolved.display()))?;
    Ok((resolved, cfg))
}

pub fn write_default_config(path: Option<&Path>, force: bool) -> Result<PathBuf> {
    let resolved = match path {
        Some(p) => p.to_path_buf(),
        None => default_config_path()?,
    };
    if resolved.exists() && !force {
        return Err(anyhow!(
            "Config already exists at {} (pass --force to overwrite)",
            resolved.display()
        ));
    }
    if let Some(parent) = resolved.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create directory {}", parent.display()))?;
    }
    let body = include_str!("../config.example.toml");
    std::fs::write(&resolved, body)
        .with_context(|| format!("Failed to write config to {}", resolved.display()))?;
    Ok(resolved)
}

/// Parses "#RRGGBB" or "RRGGBB" into `(r, g, b)`. Returns `Ok(None)` for "off".
pub fn parse_rgb_hex(s: &str) -> Result<Option<(u8, u8, u8)>> {
    let trimmed = s.trim();
    if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 {
        return Err(anyhow!("Invalid RGB color {:?} (expected #RRGGBB or off)", s));
    }
    let r = u8::from_str_radix(&hex[0..2], 16).context("invalid red hex")?;
    let g = u8::from_str_radix(&hex[2..4], 16).context("invalid green hex")?;
    let b = u8::from_str_radix(&hex[4..6], 16).context("invalid blue hex")?;
    Ok(Some((r, g, b)))
}

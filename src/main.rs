mod config;
mod launchd;
mod litra_ctl;
mod powerplay;
mod superstrike;
mod transport;
mod watch;

use std::path::{Path, PathBuf};

use anyhow::Result;
use clap::{Parser, Subcommand};
use futures::executor::block_on;
use hidapi::HidApi;
use hidpp::{
    device::Device,
    feature::{
        color_led_effects::ColorLedEffectsFeature,
        device_type_and_name::DeviceTypeAndNameFeature,
        extended_dpi::ExtendedDpiFeature,
        extended_report_rate::{ConnectionType, ExtendedReportRateFeature},
        onboard_profiles::OnboardProfilesFeature,
        report_rate::ReportRateFeature,
        unified_battery::UnifiedBatteryFeature,
    },
};

use crate::{
    config::{HitsConfig, load_config, write_default_config},
    transport::{POWERPLAY_PID, list_logitech_interfaces, open_hidpp_channel_for_pid},
};

#[derive(Parser)]
#[command(
    name = "logictl",
    version,
    about = "Set-and-forget Rust replacement for Logitech G Hub on macOS"
)]
struct Cli {
    /// Override path to config.toml (defaults to ~/.config/logictl/config.toml)
    #[arg(short, long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Generate ~/.config/logictl/config.toml pre-populated with your settings
    InitConfig {
        /// Overwrite existing config file
        #[arg(long)]
        force: bool,
    },
    /// Show concise live status of mouse, POWERPLAY, and Litra Glow
    Status,
    /// Apply all configured settings from config.toml to hardware (skips redundant flash writes)
    Apply {
        /// Skip the mouse (only apply POWERPLAY + Litra)
        #[arg(long)]
        skip_mouse: bool,
    },
    /// Watch for Logitech USB arrivals (KVM / USB switch / wake) and automatically apply config
    Watch {
        /// Quiet debounce window in milliseconds after USB arrival burst
        #[arg(long, default_value_t = 800)]
        debounce_ms: u64,
    },
    /// Detailed read-only probe of connected Logitech HID++ devices and features
    Probe {
        /// Optional path to dump raw onboard profile sectors
        #[arg(long)]
        dump_onboard: Option<String>,
    },
    /// Control Logitech Litra Glow
    Litra {
        #[command(subcommand)]
        action: LitraAction,
    },
    /// Control POWERPLAY mat LED
    Powerplay {
        #[command(subcommand)]
        action: PowerplayAction,
    },
    /// Control PRO X2 SUPERSTRIKE mouse
    Mouse {
        #[command(subcommand)]
        action: MouseAction,
    },
    /// Install a macOS LaunchAgent (defaults to `watch` mode for KVM/hotplug auto-apply)
    InstallAgent {
        /// Path to installed logictl binary (defaults to current executable)
        #[arg(long)]
        bin: Option<PathBuf>,
        /// Run `logictl apply` once at login and exit instead of watching for USB hotplug
        #[arg(long)]
        once: bool,
        /// Debounce window in ms when running in watch mode
        #[arg(long, default_value_t = 800)]
        debounce_ms: u64,
    },
    /// Remove the macOS LaunchAgent
    UninstallAgent,
}

#[derive(Subcommand)]
enum LitraAction {
    /// Turn Litra Glow on
    On,
    /// Turn Litra Glow off
    Off,
    /// Toggle Litra Glow power
    Toggle,
    /// Set brightness (lumens or percent) and/or color temperature
    Set {
        /// Brightness in lumens (20..=250 for Litra Glow)
        #[arg(long)]
        lumens: Option<u16>,
        /// Brightness percentage (0..=100)
        #[arg(long)]
        percent: Option<u8>,
        /// Color temperature in Kelvin (2700..=6500, step 100)
        #[arg(long)]
        temp: Option<u16>,
    },
}

#[derive(Subcommand)]
enum PowerplayAction {
    /// Set logo LED hex color (e.g. "#00265d") or "off"
    Color {
        color: String,
        /// Skip non-volatile EEPROM persistence attempt
        #[arg(long)]
        volatile: bool,
    },
}

#[derive(Subcommand)]
enum MouseAction {
    /// Toggle hardware Onboard Memory Mode (on / off)
    Onboard {
        /// "on" or "off"
        mode: String,
        /// Optional 1-based profile slot to activate when turning onboard mode on
        #[arg(long)]
        slot: Option<u8>,
    },
    /// Set live HITS analog trigger & haptics parameters via 0x1B0C
    Hits {
        #[arg(long)]
        actuation: u8,
        #[arg(long)]
        haptics: u8,
        #[arg(long)]
        rapid_trigger: u8,
        #[arg(long, default_value_t = false)]
        rapid_trigger_enabled: bool,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::InitConfig { force } => {
            let path = write_default_config(cli.config.as_deref(), force)?;
            println!("Wrote default config to {}", path.display());
            Ok(())
        }
        Commands::Status => block_on(cmd_status()),
        Commands::Apply { skip_mouse } => {
            block_on(cmd_apply(cli.config.as_deref(), skip_mouse))
        }
        Commands::Watch { debounce_ms } => watch::watch_with_config(cli.config, debounce_ms, |p| {
            block_on(apply_best_effort(p))
        }),
        Commands::Probe { dump_onboard } => block_on(cmd_probe(dump_onboard)),
        Commands::Litra { action } => cmd_litra(action),
        Commands::Powerplay { action } => block_on(cmd_powerplay(action)),
        Commands::Mouse { action } => block_on(cmd_mouse(action)),
        Commands::InstallAgent {
            bin,
            once,
            debounce_ms,
        } => {
            let (plist, log) = launchd::install_agent(bin, !once, debounce_ms)?;
            println!(
                "Installed LaunchAgent ({}) at {}",
                if once { "login one-shot" } else { "USB hotplug watch" },
                plist.display()
            );
            println!("Logs: {}", log.display());
            Ok(())
        }
        Commands::UninstallAgent => {
            let plist = launchd::uninstall_agent()?;
            println!("Removed LaunchAgent at {}", plist.display());
            Ok(())
        }
    }
}

async fn cmd_status() -> Result<()> {
    let api = HidApi::new()?;

    println!("== Mouse ==");
    match open_hidpp_channel_for_pid(&api, POWERPLAY_PID).await {
        Ok(chan) => {
            match superstrike::get_status(chan.clone()).await {
                Ok(m) => {
                    println!("  Device:    {} (idx 0x{:02x})", m.name, m.device_index);
                    if let Some(pct) = m.battery_percent {
                        println!(
                            "  Battery:   {}% ({})",
                            pct,
                            m.battery_status.as_deref().unwrap_or("Unknown")
                        );
                    }
                    if let (Some(x), Some(y)) = (m.dpi_x, m.dpi_y) {
                        println!(
                            "  DPI / LOD: {}x{} DPI (LOD: {})",
                            x,
                            y,
                            m.lod.as_deref().unwrap_or("?")
                        );
                    }
                    if m.wired_rate.is_some() || m.wireless_rate.is_some() {
                        println!(
                            "  Polling:   wireless={} wired={}",
                            m.wireless_rate.as_deref().unwrap_or("?"),
                            m.wired_rate.as_deref().unwrap_or("?")
                        );
                    }
                    if let Some(mode) = m.onboard_mode {
                        println!(
                            "  Memory:    {:?} (profile slot: {:?}, dpi slot: {:?}, format: {:?})",
                            mode, m.current_profile, m.active_dpi_slot, m.profile_format
                        );
                    }
                    if let (Some(l), Some(r)) = (m.hits_left, m.hits_right) {
                        println!(
                            "  HITS L/R:  L(ap={}, hap={}, rt={} [{}])  R(ap={}, hap={}, rt={} [{}])",
                            l.actuation_point,
                            l.click_haptics,
                            l.rapid_trigger,
                            if l.rapid_trigger_enabled { "on" } else { "off" },
                            r.actuation_point,
                            r.click_haptics,
                            r.rapid_trigger,
                            if r.rapid_trigger_enabled { "on" } else { "off" },
                        );
                    }
                }
                Err(e) => println!("  Unavailable: {e:#}"),
            }

            println!("\n== POWERPLAY ==");
            match powerplay::get_status(chan).await {
                Ok(p) => {
                    println!(
                        "  Logo LED:  {} (control: {})",
                        p.current_color,
                        p.sw_control.as_deref().unwrap_or("?")
                    );
                }
                Err(e) => println!("  Unavailable: {e:#}"),
            }
        }
        Err(e) => {
            println!("  POWERPLAY receiver not found: {e:#}");
        }
    }

    println!("\n== Litra Glow ==");
    match litra_ctl::get_status() {
        Ok(lights) if lights.is_empty() => println!("  Not connected"),
        Ok(lights) => {
            for l in lights {
                println!(
                    "  {}: {} | {} lm ({}%, range {}..={}) | {}K",
                    l.device_type,
                    if l.is_on { "ON" } else { "OFF" },
                    l.brightness_lumens,
                    l.brightness_percent,
                    l.min_lumens,
                    l.max_lumens,
                    l.temperature_k
                );
            }
        }
        Err(e) => println!("  Error: {e:#}"),
    }

    Ok(())
}

async fn cmd_apply(config_path: Option<&Path>, skip_mouse: bool) -> Result<()> {
    let (resolved, cfg) = load_config(config_path)?;
    println!("Applying configuration from {}", resolved.display());

    let api = HidApi::new()?;
    let need_receiver = cfg.powerplay.is_some() || (!skip_mouse && cfg.mouse.is_some());
    let chan = if need_receiver {
        Some(open_hidpp_channel_for_pid(&api, POWERPLAY_PID).await?)
    } else {
        None
    };

    if let (Some(pp_cfg), Some(ch)) = (&cfg.powerplay, &chan) {
        let changed = powerplay::apply_config(ch.clone(), pp_cfg).await?;
        println!(
            "  [ok] POWERPLAY LED -> {} ({})",
            pp_cfg.led_color,
            if changed { "updated" } else { "already synced" }
        );
    }

    if !skip_mouse {
        if let (Some(m_cfg), Some(ch)) = (&cfg.mouse, &chan) {
            let outcome = superstrike::apply_config(ch.clone(), m_cfg).await?;
            let active_dpi = m_cfg
                .dpi_levels
                .get(usize::from(m_cfg.active_dpi_index.saturating_sub(1)))
                .copied()
                .unwrap_or(0);
            let note = match (
                outcome.flash_written,
                outcome.mode_updated,
                outcome.dpi_slot_updated,
            ) {
                (true, _, _) => "flashed slot",
                (false, true, _) | (false, _, true) => "flash unchanged, refreshed active state",
                (false, false, false) => "already synced, flash skipped",
            };
            println!(
                "  [ok] Mouse slot {} -> {} DPI ({} Hz), G4={}, G5={}, onboard_mode={} ({note})",
                m_cfg.profile_slot,
                active_dpi,
                m_cfg.polling_rate_hz,
                m_cfg.buttons.g4,
                m_cfg.buttons.g5,
                m_cfg.onboard_mode
            );
        }
    }

    if let Some(litra_cfg) = &cfg.litra_glow {
        litra_ctl::apply_config(litra_cfg)?;
        let br = match (litra_cfg.brightness_lumens, litra_cfg.brightness_percent) {
            (Some(lm), _) => format!("{lm} lm"),
            (None, Some(pct)) => format!("{pct}%"),
            (None, None) => "unchanged".into(),
        };
        println!("  [ok] Litra Glow -> {}, {}K", br, litra_cfg.temperature_k);
    }

    Ok(())
}

/// Best-effort apply used by `logictl watch`: reloads config fresh on every USB arrival,
/// applies each configured device independently, and returns `true` iff every configured
/// device succeeded without error.
async fn apply_best_effort(config_path: Option<&Path>) -> bool {
    let (_, cfg) = match load_config(config_path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("  [err] config load failed: {e:#}");
            return false;
        }
    };

    let mut all_ok = true;

    let api = match HidApi::new() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("  [err] HidApi init failed: {e:#}");
            return false;
        }
    };

    let need_receiver = cfg.powerplay.is_some() || cfg.mouse.is_some();
    if need_receiver {
        match open_hidpp_channel_for_pid(&api, POWERPLAY_PID).await {
            Ok(chan) => {
                if let Some(pp_cfg) = &cfg.powerplay {
                    match powerplay::apply_config(chan.clone(), pp_cfg).await {
                        Ok(changed) => println!(
                            "  [ok] POWERPLAY LED -> {} ({})",
                            pp_cfg.led_color,
                            if changed { "updated" } else { "synced" }
                        ),
                        Err(e) => {
                            eprintln!("  [warn] POWERPLAY apply failed: {e:#}");
                            all_ok = false;
                        }
                    }
                }
                if let Some(m_cfg) = &cfg.mouse {
                    match superstrike::apply_config(chan, m_cfg).await {
                        Ok(o) => {
                            let active_dpi = m_cfg
                                .dpi_levels
                                .get(usize::from(m_cfg.active_dpi_index.saturating_sub(1)))
                                .copied()
                                .unwrap_or(0);
                            println!(
                                "  [ok] Mouse -> {} DPI (flash={}, mode_upd={}, dpi_upd={})",
                                active_dpi, o.flash_written, o.mode_updated, o.dpi_slot_updated
                            );
                        }
                        Err(e) => {
                            eprintln!("  [warn] Mouse apply failed: {e:#}");
                            all_ok = false;
                        }
                    }
                }
            }
            Err(e) => {
                eprintln!("  [warn] POWERPLAY receiver unavailable: {e:#}");
                all_ok = false;
            }
        }
    }

    if let Some(litra_cfg) = &cfg.litra_glow {
        match litra_ctl::apply_config(litra_cfg) {
            Ok(()) => {
                let br = match (litra_cfg.brightness_lumens, litra_cfg.brightness_percent) {
                    (Some(lm), _) => format!("{lm} lm"),
                    (None, Some(pct)) => format!("{pct}%"),
                    (None, None) => "unchanged".into(),
                };
                println!("  [ok] Litra Glow -> {}, {}K", br, litra_cfg.temperature_k);
            }
            Err(e) => {
                eprintln!("  [warn] Litra Glow apply failed: {e:#}");
                all_ok = false;
            }
        }
    }

    all_ok
}

fn cmd_litra(action: LitraAction) -> Result<()> {
    match action {
        LitraAction::On => {
            litra_ctl::set_power(true)?;
            println!("Litra Glow: ON");
        }
        LitraAction::Off => {
            litra_ctl::set_power(false)?;
            println!("Litra Glow: OFF");
        }
        LitraAction::Toggle => {
            let now_on = litra_ctl::toggle_power()?;
            println!("Litra Glow: {}", if now_on { "ON" } else { "OFF" });
        }
        LitraAction::Set {
            lumens,
            percent,
            temp,
        } => {
            litra_ctl::set_light(lumens, percent, temp, None)?;
            println!("Updated Litra Glow settings");
        }
    }
    Ok(())
}

async fn cmd_powerplay(action: PowerplayAction) -> Result<()> {
    let api = HidApi::new()?;
    let chan = open_hidpp_channel_for_pid(&api, POWERPLAY_PID).await?;
    match action {
        PowerplayAction::Color { color, volatile } => {
            powerplay::set_led_color(chan, &color, !volatile).await?;
            println!("POWERPLAY LED -> {color}");
        }
    }
    Ok(())
}

async fn cmd_mouse(action: MouseAction) -> Result<()> {
    let api = HidApi::new()?;
    let chan = open_hidpp_channel_for_pid(&api, POWERPLAY_PID).await?;
    match action {
        MouseAction::Onboard { mode, slot } => {
            let enabled = match mode.to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "onboard" => true,
                "off" | "false" | "0" | "host" => false,
                _ => anyhow::bail!("Expected 'on' or 'off', got {mode:?}"),
            };
            superstrike::set_onboard_mode(chan, enabled, slot).await?;
            println!(
                "Mouse memory mode -> {}",
                if enabled { "Onboard" } else { "Host" }
            );
        }
        MouseAction::Hits {
            actuation,
            haptics,
            rapid_trigger,
            rapid_trigger_enabled,
        } => {
            let hits = HitsConfig {
                actuation_point: actuation,
                click_haptics: haptics,
                rapid_trigger,
                rapid_trigger_enabled,
            };
            superstrike::set_hits_live(chan, &hits).await?;
            println!(
                "Mouse HITS -> actuation={}, haptics={}, rapid_trigger={} ({})",
                actuation,
                haptics,
                rapid_trigger,
                if rapid_trigger_enabled { "on" } else { "off" }
            );
        }
    }
    Ok(())
}

async fn cmd_probe(dump_onboard: Option<String>) -> Result<()> {
    let api = HidApi::new()?;
    let ifaces = list_logitech_interfaces(&api);

    println!("=== Logitech HID Interfaces ({}) ===", ifaces.len());
    for i in &ifaces {
        println!(
            "  {:04x}:{:04x} if={} up=0x{:04x} u=0x{:04x} product={:?} mfr={:?} serial={:?}",
            i.vendor_id,
            i.product_id,
            i.interface_number,
            i.usage_page,
            i.usage,
            i.product,
            i.manufacturer,
            i.serial
        );
    }

    println!("\n=== Litra Glow ===");
    match litra_ctl::get_status() {
        Ok(lights) if lights.is_empty() => println!("  No Litra devices found"),
        Ok(lights) => {
            for l in lights {
                println!(
                    "  {} (serial={:?}): power={} brightness={}% ({} lm, range {}..={}) temp={}K",
                    l.device_type,
                    l.serial,
                    if l.is_on { "ON" } else { "OFF" },
                    l.brightness_percent,
                    l.brightness_lumens,
                    l.min_lumens,
                    l.max_lumens,
                    l.temperature_k
                );
            }
        }
        Err(e) => println!("  Error querying Litra: {e:#}"),
    }

    println!("\n=== POWERPLAY & Paired Devices (PID 0x{:04x}) ===", POWERPLAY_PID);
    let chan = match open_hidpp_channel_for_pid(&api, POWERPLAY_PID).await {
        Ok(c) => c,
        Err(e) => {
            println!("  Could not open POWERPLAY HID++ channel: {e:#}");
            return Ok(());
        }
    };

    for dev_idx in [0xffu8, 0, 1, 2, 3, 4, 5, 6, 7, 8] {
        let mut dev = match Device::new(chan.clone(), dev_idx).await {
            Ok(d) => d,
            Err(_) => continue,
        };

        let features = dev.enumerate_features().await?.unwrap_or_default();
        let name = if let Some(dtn) = dev.get_feature::<DeviceTypeAndNameFeature>() {
            dtn.get_whole_device_name()
                .await
                .unwrap_or_else(|_| "<unknown>".into())
        } else {
            "<unnamed>".into()
        };

        println!(
            "\n--- Device idx=0x{:02x} name={:?} protocol={:?} ({} features) ---",
            dev_idx,
            name,
            dev.protocol_version,
            features.len()
        );
        for (slot_i, f) in features.iter().enumerate() {
            println!(
                "  [slot {:02}] 0x{:04x} v{} (type={:?})",
                slot_i + 1,
                f.id,
                f.version,
                f.typ
            );
        }

        if let Some(batt) = dev.get_feature::<UnifiedBatteryFeature>() {
            if let Ok(st) = batt.get_battery_info().await {
                println!("  Battery (0x1004): {:?}", st);
            }
        }

        if let Some(dpi) = dev.get_feature::<ExtendedDpiFeature>() {
            if let Ok(params) = dpi.get_sensor_dpi_parameters(0).await {
                println!("  ExtendedDPI (0x2202): {:?}", params);
            }
        }

        if let Some(rr) = dev.get_feature::<ExtendedReportRateFeature>() {
            println!(
                "  ExtendedReportRate (0x8061): wired={:?} wireless={:?}",
                rr.get_report_rate(ConnectionType::Wired).await,
                rr.get_report_rate(ConnectionType::GamingWireless).await
            );
        } else if let Some(rr) = dev.get_feature::<ReportRateFeature>() {
            println!("  ReportRate (0x8060): {:?}", rr.get_report_rate().await);
        }

        if let Some(led) = dev.get_feature::<ColorLedEffectsFeature>() {
            if let Ok(info) = led.get_info().await {
                println!("  ColorLedEffects (0x8070): {:?}", info);
                for z in 0..info.zone_count {
                    if let Ok(cur) = led.get_current_color(z).await {
                        println!(
                            "    zone {z} current color: #{:02x}{:02x}{:02x}",
                            cur.red, cur.green, cur.blue
                        );
                    }
                }
            }
        }

        if let Some(obp) = dev.get_feature::<OnboardProfilesFeature>() {
            if let Ok(info) = obp.get_info().await {
                println!("  OnboardProfiles (0x8100): {:?}", info);
                println!("    mode: {:?}", obp.get_mode().await);
                println!("    current_profile: {:?}", obp.get_current_profile().await);
                if let Ok(dir) = obp.read_directory(&info).await {
                    println!("    directory: {:?}", dir);
                    if let Some(dump_path) = &dump_onboard {
                        let mut dump = String::new();
                        let mut sectors: Vec<u16> = vec![0x0000, 0x0100];
                        for entry in &dir {
                            if !sectors.contains(&entry.sector) {
                                sectors.push(entry.sector);
                            }
                        }
                        for sector in sectors {
                            match superstrike::read_sector(&obp, &info, sector).await {
                                Ok(bytes) => {
                                    dump.push_str(&format!(
                                        "sector 0x{:04x} ({} bytes):\n",
                                        sector,
                                        bytes.len()
                                    ));
                                    for (row, chunk) in bytes.chunks(16).enumerate() {
                                        let hex: Vec<String> =
                                            chunk.iter().map(|b| format!("{:02x}", b)).collect();
                                        dump.push_str(&format!(
                                            "  {:04x}: {}\n",
                                            row * 16,
                                            hex.join(" ")
                                        ));
                                    }
                                }
                                Err(e) => {
                                    dump.push_str(&format!(
                                        "# sector 0x{:04x} err: {e:#}\n",
                                        sector
                                    ));
                                }
                            }
                        }
                        std::fs::write(dump_path, dump)?;
                        println!("    Wrote raw onboard memory dump to {dump_path}");
                    }
                }
            }
        }
    }

    Ok(())
}

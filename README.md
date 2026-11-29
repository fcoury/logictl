# logictl

Lightweight, set-and-forget Rust replacement for Logitech G Hub on macOS.

Built on top of [`openlogi-hidpp`](https://crates.io/crates/openlogi-hidpp), [`litra`](https://crates.io/crates/litra), and [`hidapi`](https://crates.io/crates/hidapi), with native support for:

- **Logitech G PRO X2 SUPERSTRIKE** (HID++ 4.2):
  - Programs hardware **Onboard Memory** (`0x8100` Profile Format 8 with CRC-16/CCITT-FALSE verification) and enables **Onboard Memory Mode** so DPI, polling rate, button mappings (including Volume Up/Down Consumer Control keys), and HITS settings persist in hardware.
  - **Zero-flash-wear `apply`**: compares flash before writing and skips flashing whenever the onboard profile already matches `config.toml`.
  - Live read/write for **HITS** analog triggers & haptics (`0x1B0C`), battery (`0x1004`), Extended DPI (`0x2202`), and Extended Report Rate (`0x8061`).
- **Logitech POWERPLAY** (`idx 0x07` on `046d:c53a`):
  - Firmware logo LED color (`0x8070`), releasing G Hub software control back to firmware.
- **Logitech Litra Glow** (`046d:c900`):
  - Power (`on` / `off` / `toggle`), brightness (lumens `20..=250` or percentage), and color temperature (`2700K..=6500K`).
- **KVM / USB Switch Auto-Apply (`logictl watch`)**:
  - Native macOS `IOKit` (`IOHIDManager`) USB hotplug listener (~2–3 MB RAM, 0% CPU idle) that automatically re-applies your config whenever you switch your peripherals back to your Mac.

## Quick Start

```sh
# 1. Generate ~/.config/logictl/config.toml
logictl init-config

# 2. Check live hardware state
logictl status

# 3. Apply config to hardware (quit Logitech G Hub first!)
logictl apply

# 4. Install macOS LaunchAgent (runs `logictl watch` for automatic KVM/hotplug re-apply)
logictl install-agent
# Or for a one-shot login-only apply with no resident watcher:
# logictl install-agent --once
```

## Day-to-Day Commands

```sh
logictl status                                  # Battery %, DPI, onboard mode, HITS, POWERPLAY LED, Litra state
logictl apply                                   # Apply ~/.config/logictl/config.toml (skips redundant flash writes)
logictl watch                                   # Watch for Logitech USB arrivals (KVM / wake) and auto-apply
logictl litra toggle                            # Toggle Litra Glow on/off
logictl litra set --lumens 20 --temp 5000       # Set Litra Glow brightness & temperature
logictl powerplay color "#00265d"               # Set POWERPLAY logo LED color (or "off")
logictl mouse onboard on --slot 1               # Enable hardware onboard memory mode
logictl mouse hits --actuation 5 --haptics 3 --rapid-trigger 2
logictl probe --dump-onboard backup.txt         # Read-only hardware & feature inspection
logictl install-agent                           # Enable LaunchAgent (watch mode; logs at ~/Library/Logs/logictl.log)
logictl uninstall-agent                         # Remove LaunchAgent
```

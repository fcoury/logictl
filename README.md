# logictl

Lightweight, set-and-forget Rust replacement for Logitech G Hub on macOS.

Built on top of [`openlogi-hidpp`](https://crates.io/crates/openlogi-hidpp), [`litra`](https://crates.io/crates/litra), and [`hidapi`](https://crates.io/crates/hidapi), with native support for:

- **Logitech G PRO X2 SUPERSTRIKE** (HID++ 4.2):
  - Programs hardware **Onboard Memory** (`0x8100` Profile Format 8 with CRC-16/CCITT-FALSE verification) and enables **Onboard Memory Mode** so DPI, polling rate, button mappings (including Volume Up/Down Consumer Control keys), and HITS settings persist in hardware with **zero background daemon**.
  - Live read/write for **HITS** analog triggers & haptics (`0x1B0C`), battery (`0x1004`), Extended DPI (`0x2202`), and Extended Report Rate (`0x8061`).
- **Logitech POWERPLAY** (`idx 0x07` on `046d:c53a`):
  - Firmware logo LED color (`0x8070`), releasing G Hub software control and persisting to non-volatile memory when supported.
- **Logitech Litra Glow** (`046d:c900`):
  - Power (`on` / `off` / `toggle`), brightness (lumens `20..=250` or percentage), and color temperature (`2700K..=6500K`).

## Quick Start

```sh
# 1. Generate ~/.config/logictl/config.toml (pre-seeded with your G Hub settings)
logictl init-config

# 2. Check live hardware state
logictl status

# 3. Apply config to hardware (quit Logitech G Hub first!)
logictl apply

# 4. Optional: install a one-shot macOS LaunchAgent (runs `logictl apply` at login, then exits)
logictl install-agent
```

## Day-to-Day Commands

```sh
logictl status                                  # Battery %, DPI, onboard mode, HITS, POWERPLAY LED, Litra state
logictl apply                                   # Apply ~/.config/logictl/config.toml
logictl litra toggle                            # Toggle Litra Glow on/off
logictl litra set --lumens 20 --temp 5000       # Set Litra Glow brightness & temperature
logictl powerplay color "#00265d"               # Set POWERPLAY logo LED color (or "off")
logictl mouse onboard on --slot 1               # Enable hardware onboard memory mode
logictl mouse hits --actuation 5 --haptics 3 --rapid-trigger 2
logictl probe --dump-onboard backup.txt         # Read-only hardware & feature inspection
```

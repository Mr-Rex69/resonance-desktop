# Resonance Desktop

A lightweight, pure-Rust desktop client for [Resonance](https://resonance.env.pm) scrobbling, live website Now Playing, and Discord Rich Presence on **Linux**, **Windows**, and **macOS**.

## Features

- **Minimal dark UI** built with `egui` / `eframe` (`glow` OpenGL backend) — single binary, fast startup, low RAM usage.
- **Floating mini-player / overlay mode** — always-on-top compact card with album art, track info, live progress bar, and status indicators.
- **Accurate scrobbling** — counts only active playing wall-clock time, submits at `min(duration / 2, 4 min)` (fallback `4 min`), and handles seeks/pauses without inflating listen time.
- **Persistent offline retry queue** — bundled SQLite queue with exponential backoff (`15s` → `3600s`), pending list viewer, and one-click **Retry Now**.
- **Website Now Playing** — automatic refresh (`60s` interval, `180s` expiry) with immediate expiry on pause, stop, toggle off, or exit.
- **Discord Rich Presence** — direct IPC client (Unix sockets on Linux/macOS including Flatpak/Snap paths, named pipes on Windows), album artwork lookup, seek refresh, toggle, and custom App ID support.
- **Native OS media detection:**
  - **Linux:** MPRIS2 over D-Bus (signal-driven, full browser URL domain filtering).
  - **Windows:** WinRT SMTC (`GlobalSystemMediaTransportControlsSessionManager`, app-level source filtering; note SMTC does not expose browser tab URLs).
  - **macOS:** AppleScript/`osascript` integration for Music, Spotify, and major browsers (supports tab URL domain filtering).
- **OS-native credential storage** — Secret Service/KWallet on Linux, Credential Manager on Windows, and Keychain on macOS (pure-Rust crypto, no OpenSSL dependency).
- **System tray & Launch at login** — native StatusNotifierItem tray on Linux, `tray-icon` on Windows/macOS, plus autostart toggle.
- **Diagnostics** — live memory usage, CPU usage, uptime, and scrollable log tail inside Settings.

## Building from source

Requires Rust (edition 2024, `rustc >= 1.85`).

### Linux
System headers required for D-Bus / Wayland / X11 / OpenGL:
- Arch: `dbus libxkbcommon wayland mesa`
- Debian/Ubuntu: `libdbus-1-dev libxkbcommon-dev libwayland-dev libgl1-mesa-dev pkg-config`

```bash
cargo build --release
./target/release/resonance-desktop
```

### Windows & macOS
```bash
cargo build --release
```

## Running tests

```bash
cargo test --workspace
```

## License

MIT — see [LICENSE](LICENSE).

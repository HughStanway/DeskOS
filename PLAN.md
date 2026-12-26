# DeskOS — Smart Desk Display & Home Hub Architecture Plan

## 1. Overview
A lightweight, LAN-only smart desk display and home hub powered by a **Waveshare ESP32-S3-Touch-LCD-7** (`800×480`, RGB565, capacitive touch `GT911`) acting as a thin display client, paired with a self-hosted **Rust** server that handles all external integrations, UI rendering, multi-page navigation, and Home Assistant control logic.

The ESP32 client connects **only** to the DeskOS Rust server over a single persistent LAN WebSocket—it never stores API keys, CalDAV credentials, or Home Assistant tokens, and never touches the public internet.

```text
  Open-Meteo (HTTP) ──┐
  iCloud CalDAV     ──┼──► [ DeskOS Rust Server ] ◄══ Single LAN WebSocket ══► [ ESP32-S3 / sim ]
  Home Assistant WS ──┘     (all secrets & logic)        (RLE patches + taps)    (thin client)
```

### Hardware Target
- **Board:** Waveshare ESP32-S3-Touch-LCD-7 (`800×480` parallel RGB IPS TFT, 8 MB PSRAM, 16 MB Flash, `GT911` capacitive touch)
- **Power:** 5V / 1A+ USB-C power supply (draws ~450 mA)
- **Extras:** USB-C data cable for flashing (UART port), optional 3D-printed case/stand or deep frame (PCB ~193 × 111 mm)

---

## 2. Core Design Principles
1. **Server as the Single Source of Truth:** All credentials, API integrations, page state, layout, typography, and rendering live on the Rust server. The ESP32 firmware stays small and rarely needs reflashing when the UI evolves.
2. **Pre-rendered RGB565 + Automatic Dirty-Rect Patching:** The server renders views to SVG, rasterizes via `resvg` + `tiny-skia` into little-endian RGB565, diffs against the client's previous framebuffer in memory (`< 0.5 ms`), and pushes only the changed bounding rectangle encoded with lightweight **RGB565 RLE** (~10–25× compression on dark UIs; ~2–4 KB for button/clock updates, ~40–70 KB for full page switches).
3. **Push Over a Single Persistent WebSocket:** Zero idle polling. Minute ticks, weather/calendar updates, and Home Assistant WebSocket state changes are pushed immediately to connected displays.
4. **Local Micro-Interaction Primitives:** Clients receive lightweight control metadata (`Tap` hit-boxes and `Slider` tracks) so taps show 0 ms local press highlights and dimmers/sliders drag at 60 FPS locally, confirmed by crisp server patches on release.
5. **Local Simulator First:** A companion desktop binary (`sim` using `minifb`) speaks the exact same wire protocol as the ESP32-S3 so full-hub iteration and testing happen on desktop without hardware.

---

## 3. Repository Structure (Cargo Workspace)

```text
DeskOS/
├── Cargo.toml            # Workspace root (members: ["protocol", "server", "sim"])
├── Makefile              # build, test, release, run-server, run-sim, clean
├── PLAN.md               # This file
├── config.example.toml   # Committed configuration template
├── config.toml           # Local configuration (gitignored)
├── protocol/             # Shared wire format, RGB565 RLE codec & control messages
├── server/
│   ├── Cargo.toml        # axum (ws), tokio, reqwest, resvg, roxmltree, chrono, toml, tracing
│   └── src/
│       ├── main.rs       # Server bootstrap, structured tracing, WebSocket compositor loop
│       ├── config.rs     # Strict config.toml loader (exits code 1 if missing/invalid)
│       ├── controls.rs   # Shared smart-home ControlState & Page routing (local demo; HA hook point)
│       ├── weather.rs    # Open-Meteo current + daily + 12h hourly poller
│       ├── calendar.rs   # Private CalDAV client (Apple iCloud discovery + REPORT)
│       ├── ical.rs       # RFC 5545 VEVENT + RRULE/EXDATE parser
│       └── render.rs     # Matte-graphite instrument SVG -> RGB565 renderer (Home, Controls, Agenda)
├── sim/
│   ├── Cargo.toml        # minifb, tungstenite, protocol, serde, toml
│   └── src/
│       └── main.rs       # Desktop WebSocket display & touch/slider simulator
└── firmware/             # (Phase 5) ESP32-S3-Touch-LCD-7 thin client
```

---

## 4. Wire Protocol Specification (Phase 3+)

Over a single persistent WebSocket (`ws://<server>:3000/ws`) with standard Ping/Pong keepalives (~15–30s) and client auto-reconnect:

### JSON Text Messages (Control Plane)
- **Client → Server:**
  - `hello`: `{ "type": "hello", "width": 800, "height": 480, "client_id": "desk-1" }`
  - `refresh`: `{ "type": "refresh" }`
  - `tap`: `{ "type": "tap", "id": "light.desk" }`
  - `slider`: `{ "type": "slider", "id": "light.desk.brightness", "value": 72, "final": true }`
  - `wake` *(Phase 6)*: `{ "type": "wake" }` — sent when tapped while display power is off.
- **Server → Client:**
  - `controls`: Active interactive descriptors for the current view:
    - `Tap { id, rect, highlight_rgb565 }` — 0 ms local press highlight on touch.
    - `Slider { id, rect, min, max, value, horizontal, track_rgb565, fill_rgb565 }` — 60 FPS local bar fill on drag with throttled `slider` updates to server.
  - `power` *(Phase 6)*: `{ "type": "power", "on": false, "brightness": 0 }` — controls physical LCD backlight on ESP32-S3 (and simulated blanking in `sim`).

### Binary Messages (Pixel Plane, Server → Client)
Fixed **12-byte little-endian header** followed by pixel payload:
```text
[ msg_type: u8 ] [ encoding: u8 ] [ x: u16 ] [ y: u16 ] [ w: u16 ] [ h: u16 ] [ seq: u16 ] [ payload... ]
```
- `msg_type`: `1` = Full Frame, `2` = Dirty-Rect Patch.
- `encoding`: `0` = Raw RGB565 LE, `1` = **RGB565 RLE** (PackBits-style on `u16` pixels: control byte `0..127` repeats next `u16` pixel `n + 1` times; `128..255` copies `(n & 0x7F) + 1` literal `u16` pixels). Decodes directly into PSRAM with zero extra scratch buffer.

---

## 5. Development Roadmap

### Phase 0: Workspace Skeleton *(Completed)*
- Cargo workspace (`server`, `sim`), `Makefile`, and end-to-end SVG → `resvg` → RGB565 → `minifb` pipeline.

### Phase 1: Weather Display & Visual Polish *(Completed)*
- Open-Meteo background poller (current conditions, daily high/low/rain, and next 12 hours starting at `Now`).
- Responsive layout dynamically sized to configured display dimensions.
- Unslopped matte-graphite instrument UI with monochrome line weather icons, smooth warm-amber 12-hour temperature curve with even-step Y-axis, rain probability bars, and precision time-axis ticks.

### Phase 2: Private CalDAV Calendar, `config.toml` & Structured Logging *(Completed)*
- Migrated `server` and `sim` configuration to `config.toml` (exiting code `1` if missing or invalid).
- Private CalDAV client supporting Apple iCloud discovery (`PROPFIND` principal → partitioned `calendar-home-set` → `VEVENT` calendar list with optional `include` filter → date-range `REPORT`) and RFC 5545 `RRULE`/`EXDATE` parsing.
- Populated **Schedule** panel grouped by day (`Today`, `Tomorrow`, etc.) with ongoing-event amber highlight.
- Structured `tracing` logging across startup, frame rendering, weather polling, and CalDAV sync (compact or JSON format, `RUST_LOG` override).

### Phase 3: Display-Server Transport & Compositor *(Completed)*
- Add shared workspace `protocol` crate defining the binary frame header, RGB565 RLE encoder/decoder, dirty-rect differ, and JSON control/input messages.
- Upgrade `server` to expose `GET /ws` (WebSocket) with per-client framebuffer diffing and event-driven push (minute tick, weather/calendar updates, touch events), removing the old HTTP frame polling endpoint.
- Upgrade `sim` to connect over WebSocket, decode full frames and RLE dirty-rect patches, handle mouse clicks/drags against active controls, and render 0 ms local press/slider feedback.

### Phase 4: Multi-Page Smart Home Hub & Home Assistant Control *(In Progress)*

#### Completed (Phase 4a — Multi-Page Navigation & Local Controls)
- Bottom-left segmented navigation rail (`Home`, `Controls`, `Agenda`) in the free sidebar space, with per-client `active_page` state in `server/src/main.rs`.
- `Controls` view with interactive light power toggles (`toggle:<id>`), 60 FPS draggable brightness sliders (`slider:<id>`), and scene presets (`scene:<id>`), plus full-height `Agenda` view for CalDAV events.
- In-memory `SharedControls` (`Arc<RwLock<ControlState>>` in `server/src/controls.rs`) seeded via `ControlState::demo_default()` and broadcast to all connected displays via `notify_tx` (`tokio::sync::watch`).

#### Wiring Home Assistant Later (Phase 4b — Drop-In Integration Notes)
When a Home Assistant instance is available on the LAN, no changes are needed to `protocol`, `sim`, or `server/src/render.rs`:
1. **Configuration (`config.toml`):** Add an optional `[home_assistant]` section (`url`, `token` Long-Lived Access Token, plus declarative `[[home_assistant.lights]]` / `[[home_assistant.scenes]]` entity IDs & display labels). When present, initialize `ControlState` with `is_demo = false` from those configured entities; when omitted, fall back to `ControlState::demo_default()`.
2. **Inbound State Sync (`server/src/home_assistant.rs`):** Spawn a background Tokio task (mirroring `weather.rs` and `calendar.rs`) that maintains a persistent WebSocket connection to `ws://<ha-host>:8123/api/websocket`, authenticates with the token, fetches initial `get_states`, and subscribes to `state_changed` events. On every matching entity update (including external wall switches or phone toggles), write the new `is_on` / `brightness` (`0..=255` mapped to `0..=100%`) into `SharedControls` and increment `notify_tx` so all displays receive an immediate RLE dirty-rect patch.
3. **Outbound Control Actions (`server/src/main.rs`):** In the WebSocket `ClientMessage::Tap` and `ClientMessage::Slider` handlers, forward non-nav events to the HA REST API (`POST /api/services/light/toggle`, `POST /api/services/light/turn_on` with `brightness_pct`, `POST /api/services/scene/turn_on`) using `Bearer <token>`. Optionally apply optimistic updates to `SharedControls` for instant feedback while HA confirms via `state_changed`.

### Phase 5: ESP32-S3 Firmware *(When Hardware Arrives)*
- Initialize parallel RGB LCD (`esp_lcd_panel_rgb` + 10–20 line SRAM bounce buffer + tuned pixel clock ~12–20 MHz), `GT911` capacitive touch, and Wi-Fi with strict timeouts and auto-reconnect.
- Connect to `ws://<server>:3000/ws` using `esp_websocket_client`, streaming RGB565 RLE frames and dirty-rect patches directly into PSRAM.
- Implement local `Tap` highlight and `Slider` drag rendering over the PSRAM framebuffer matching `sim` behavior.

### Phase 6: Display Power Management & Sleep Schedule
- **Server-owned schedule (`config.toml`):** Add optional `sleep_start` (`"22:30"`), `sleep_end` (`"07:00"`), and `wake_timeout_secs` (`60`) under `[display]`, evaluated in the configured `timezone` (supporting overnight windows wrapping past midnight).
- **Control-plane power messages (`protocol`):** Add `ServerMessage::Power { on, brightness }` and `ClientMessage::Wake` over the existing `/ws` WebSocket.
- **Zero-traffic sleep & tap-to-wake (`server`):** Skip rendering and suppress minute/weather/calendar pushes for sleeping clients. On `ClientMessage::Wake`, set `wake_until = now + wake_timeout_secs` (reset on any subsequent tap/drag), push `Power { on: true }` + a fresh synced frame, and automatically re-sleep once idle. Morning wake triggers automatically via the minute clock ticker at `sleep_end`.
- **Client backlight control (`sim` & ESP32-S3):**
  - `sim`: blanks the framebuffer to `#000000` with `[Asleep — click to wake]` in the window title, sending `Wake` on click.
  - ESP32-S3: cuts the physical LCD backlight via the onboard CH422G I/O expander while keeping `GT911` capacitive touch and WebSocket Ping/Pong alive for instant tap-to-wake.
- **Future extensibility:** Server-owned power state allows direct integration with Home Assistant presence/motion sensors or a `"Goodnight"` scene without firmware changes.

---

## 6. Running Locally
```bash
cp config.example.toml config.toml
# Edit config.toml with coordinates, timezone, and optional CalDAV credentials

# Terminal 1
make run-server

# Terminal 2
make run-sim
```
*(Linux note: `minifb` may require `libxkbcommon-dev` and `libwayland-dev`.)*

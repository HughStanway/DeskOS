use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use minifb::{Key, KeyRepeat, MouseButton, MouseMode, Window, WindowOptions};
use protocol::{
    decode_frame_packet_into, slider_value_for_pos, unpack_rgb565, ClientMessage, Control, Rect,
    ServerMessage,
};
use serde::Deserialize;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::Message;

const CONFIG_FILE_PATH: &str = "config.toml";
const RECONNECT_DELAY: Duration = Duration::from_secs(2);
const READ_POLL_TIMEOUT: Duration = Duration::from_millis(20);
const SLIDER_THROTTLE: Duration = Duration::from_millis(100);
const BG_INIT_COLOR: u32 = 0x0014_1415;

#[derive(Debug, Clone)]
struct SimConfig {
    screen_width: usize,
    screen_height: usize,
    ws_url: String,
}

#[derive(Debug, Deserialize)]
struct RawSimConfig {
    display: RawDisplay,
    sim: RawSim,
}

#[derive(Debug, Deserialize)]
struct RawDisplay {
    width: usize,
    height: usize,
}

#[derive(Debug, Deserialize)]
struct RawSim {
    ws_url: String,
}

impl SimConfig {
    fn from_toml_file(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path).map_err(|err| match err.kind() {
            ErrorKind::NotFound => format!(
                "Configuration file '{}' not found (copy config.example.toml to config.toml)",
                path.display()
            ),
            _ => format!(
                "Failed to read configuration file '{}': {err}",
                path.display()
            ),
        })?;
        Self::from_toml_str(&content)
    }

    fn from_toml_str(content: &str) -> Result<Self, String> {
        let raw: RawSimConfig =
            toml::from_str(content).map_err(|e| format!("Invalid TOML configuration: {e}"))?;

        if raw.display.width == 0 || raw.display.width > usize::from(u16::MAX) {
            return Err("display.width must be between 1 and 65535".to_string());
        }
        if raw.display.height == 0 || raw.display.height > usize::from(u16::MAX) {
            return Err("display.height must be between 1 and 65535".to_string());
        }

        let ws_url = raw.sim.ws_url.trim().to_string();
        if !ws_url.starts_with("ws://") && !ws_url.starts_with("wss://") {
            return Err("sim.ws_url must start with ws:// or wss://".to_string());
        }

        Ok(Self {
            screen_width: raw.display.width,
            screen_height: raw.display.height,
            ws_url,
        })
    }

    fn pixel_count(&self) -> usize {
        self.screen_width * self.screen_height
    }
}

enum OutgoingCmd {
    Send(ClientMessage),
    Stop,
}

enum IncomingEvent {
    FramePacket(Vec<u8>),
    Controls(Vec<Control>),
}

enum ActiveInteraction {
    Tap {
        id: String,
        rect: Rect,
        highlight_rgb565: u16,
        inside: bool,
    },
    Slider {
        id: String,
        rect: Rect,
        min: i32,
        max: i32,
        horizontal: bool,
        track_rgb565: u16,
        fill_rgb565: u16,
        value: i32,
        last_sent_val: i32,
        last_sent_at: Instant,
    },
}

fn main() {
    let config = SimConfig::from_toml_file(Path::new(CONFIG_FILE_PATH)).unwrap_or_else(|err| {
        eprintln!("Configuration error: {err}");
        std::process::exit(1);
    });

    let title = format!(
        "DeskOS Simulator — {}×{} RGB565 (R: refresh, ESC: quit)",
        config.screen_width, config.screen_height
    );
    let mut window = Window::new(
        &title,
        config.screen_width,
        config.screen_height,
        WindowOptions::default(),
    )
    .expect("failed to create simulator window");

    window.set_target_fps(60);

    let (out_tx, out_rx) = mpsc::channel::<OutgoingCmd>();
    let (in_tx, in_rx) = mpsc::channel::<IncomingEvent>();

    let ws_url = config.ws_url.clone();
    let width_u16 = config.screen_width as u16;
    let height_u16 = config.screen_height as u16;
    let net_thread = thread::spawn(move || {
        run_ws_client(ws_url, width_u16, height_u16, out_rx, in_tx);
    });

    println!(
        "DeskOS simulator ({}x{}) connecting to {}",
        config.screen_width, config.screen_height, config.ws_url
    );
    println!("Controls: click/drag interactive controls, press R to refresh, ESC to quit.");

    let mut base_buffer = vec![BG_INIT_COLOR; config.pixel_count()];
    let mut display_buffer = base_buffer.clone();
    let mut controls: Vec<Control> = Vec::new();
    let mut active: Option<ActiveInteraction> = None;
    let mut was_mouse_down = false;
    let mut needs_composite = true;

    while window.is_open() && !window.is_key_down(Key::Escape) {
        if window.is_key_pressed(Key::R, KeyRepeat::No) {
            let _ = out_tx.send(OutgoingCmd::Send(ClientMessage::Refresh));
        }

        // Drain incoming WebSocket frames and control lists.
        while let Ok(ev) = in_rx.try_recv() {
            match ev {
                IncomingEvent::FramePacket(packet) => {
                    match decode_frame_packet_into(
                        &packet,
                        &mut base_buffer,
                        config.screen_width,
                        config.screen_height,
                    ) {
                        Ok(_hdr) => needs_composite = true,
                        Err(err) => eprintln!("Frame decode error: {err}"),
                    }
                }
                IncomingEvent::Controls(new_controls) => {
                    controls = new_controls;
                }
            }
        }

        // Handle pointer input against active controls (0 ms local press / 60 FPS slider drag).
        let is_mouse_down = window.get_mouse_down(MouseButton::Left);
        let mouse_pos = window.get_mouse_pos(MouseMode::Clamp).map(|(fx, fy)| {
            let px = (fx.round() as i32).clamp(0, (config.screen_width as i32) - 1) as u16;
            let py = (fy.round() as i32).clamp(0, (config.screen_height as i32) - 1) as u16;
            (px, py)
        });

        if is_mouse_down && !was_mouse_down {
            if let Some((px, py)) = mouse_pos {
                if let Some(ctrl) = controls.iter().find(|c| c.hit_test(px, py)) {
                    active = Some(match ctrl {
                        Control::Tap {
                            id,
                            rect,
                            highlight_rgb565,
                        } => ActiveInteraction::Tap {
                            id: id.clone(),
                            rect: *rect,
                            highlight_rgb565: *highlight_rgb565,
                            inside: true,
                        },
                        Control::Slider {
                            id,
                            rect,
                            min,
                            max,
                            horizontal,
                            track_rgb565,
                            fill_rgb565,
                            ..
                        } => {
                            let val = slider_value_for_pos(*rect, *min, *max, *horizontal, px, py);
                            let _ = out_tx.send(OutgoingCmd::Send(ClientMessage::Slider {
                                id: id.clone(),
                                value: val,
                                is_final: false,
                            }));
                            ActiveInteraction::Slider {
                                id: id.clone(),
                                rect: *rect,
                                min: *min,
                                max: *max,
                                horizontal: *horizontal,
                                track_rgb565: *track_rgb565,
                                fill_rgb565: *fill_rgb565,
                                value: val,
                                last_sent_val: val,
                                last_sent_at: Instant::now(),
                            }
                        }
                    });
                    needs_composite = true;
                }
            }
        } else if is_mouse_down && was_mouse_down {
            if let (Some((px, py)), Some(act)) = (mouse_pos, active.as_mut()) {
                match act {
                    ActiveInteraction::Tap { rect, inside, .. } => {
                        let now_inside = rect.contains(px, py);
                        if *inside != now_inside {
                            *inside = now_inside;
                            needs_composite = true;
                        }
                    }
                    ActiveInteraction::Slider {
                        id,
                        rect,
                        min,
                        max,
                        horizontal,
                        value,
                        last_sent_val,
                        last_sent_at,
                        ..
                    } => {
                        let new_val = slider_value_for_pos(*rect, *min, *max, *horizontal, px, py);
                        if new_val != *value {
                            *value = new_val;
                            needs_composite = true;
                        }
                        if *value != *last_sent_val && last_sent_at.elapsed() >= SLIDER_THROTTLE {
                            let _ = out_tx.send(OutgoingCmd::Send(ClientMessage::Slider {
                                id: id.clone(),
                                value: *value,
                                is_final: false,
                            }));
                            *last_sent_val = *value;
                            *last_sent_at = Instant::now();
                        }
                    }
                }
            }
        } else if !is_mouse_down && was_mouse_down {
            if let Some(act) = active.take() {
                match act {
                    ActiveInteraction::Tap { id, inside, .. } => {
                        if inside {
                            let _ = out_tx.send(OutgoingCmd::Send(ClientMessage::Tap { id }));
                        }
                    }
                    ActiveInteraction::Slider { id, value, .. } => {
                        let _ = out_tx.send(OutgoingCmd::Send(ClientMessage::Slider {
                            id,
                            value,
                            is_final: true,
                        }));
                    }
                }
                needs_composite = true;
            }
        }
        was_mouse_down = is_mouse_down;

        if needs_composite {
            display_buffer.copy_from_slice(&base_buffer);
            if let Some(act) = &active {
                draw_local_interaction_overlay(
                    &mut display_buffer,
                    config.screen_width,
                    config.screen_height,
                    act,
                );
            }
            needs_composite = false;
        }

        window
            .update_with_buffer(&display_buffer, config.screen_width, config.screen_height)
            .expect("failed to update simulator framebuffer");
    }

    let _ = out_tx.send(OutgoingCmd::Stop);
    let _ = net_thread.join();
}

fn run_ws_client(
    ws_url: String,
    width: u16,
    height: u16,
    out_rx: mpsc::Receiver<OutgoingCmd>,
    in_tx: mpsc::Sender<IncomingEvent>,
) {
    let mut last_error: Option<String> = None;

    'reconnect: loop {
        match tungstenite::connect(&ws_url) {
            Ok((mut socket, _resp)) => {
                if last_error.take().is_some() {
                    eprintln!("Reconnected to {ws_url}");
                } else {
                    eprintln!("Connected to {ws_url}");
                }

                if let MaybeTlsStream::Plain(tcp) = socket.get_mut() {
                    let _ = tcp.set_read_timeout(Some(READ_POLL_TIMEOUT));
                    let _ = tcp.set_nodelay(true);
                }

                // Send Hello handshake
                let hello = ClientMessage::Hello {
                    width,
                    height,
                    client_id: "sim".to_string(),
                };
                if let Ok(json) = serde_json::to_string(&hello) {
                    if let Err(err) = socket.send(Message::Text(json.into())) {
                        eprintln!("Failed to send hello: {err}");
                        continue 'reconnect;
                    }
                }

                loop {
                    // Drain outgoing commands from UI thread
                    loop {
                        match out_rx.try_recv() {
                            Ok(OutgoingCmd::Stop) | Err(TryRecvError::Disconnected) => {
                                let _ = socket.close(None);
                                return;
                            }
                            Ok(OutgoingCmd::Send(msg)) => {
                                if let Ok(json) = serde_json::to_string(&msg) {
                                    if let Err(err) = socket.send(Message::Text(json.into())) {
                                        eprintln!("WebSocket send error: {err}");
                                        break;
                                    }
                                }
                            }
                            Err(TryRecvError::Empty) => break,
                        }
                    }

                    // Poll incoming WebSocket messages with short timeout
                    match socket.read() {
                        Ok(Message::Binary(bytes)) => {
                            if in_tx.send(IncomingEvent::FramePacket(bytes.to_vec())).is_err() {
                                return;
                            }
                        }
                        Ok(Message::Text(text)) => {
                            match serde_json::from_str::<ServerMessage>(text.as_str()) {
                                Ok(ServerMessage::Controls { controls }) => {
                                    if in_tx.send(IncomingEvent::Controls(controls)).is_err() {
                                        return;
                                    }
                                }
                                Err(err) => eprintln!("Invalid server JSON message: {err}"),
                            }
                        }
                        Ok(Message::Ping(payload)) => {
                            if socket.send(Message::Pong(payload)).is_err() {
                                break;
                            }
                        }
                        Ok(Message::Pong(_)) => {}
                        Ok(Message::Close(_)) => {
                            eprintln!("Server closed connection; reconnecting...");
                            break;
                        }
                        Ok(Message::Frame(_)) => {}
                        Err(tungstenite::Error::Io(ref io_err))
                            if matches!(
                                io_err.kind(),
                                ErrorKind::WouldBlock | ErrorKind::TimedOut
                            ) =>
                        {
                            continue;
                        }
                        Err(err) => {
                            eprintln!("WebSocket disconnected ({err}); retrying...");
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                let err_str = err.to_string();
                if last_error.as_deref() != Some(&err_str) {
                    eprintln!("Connection error ({ws_url}): {err_str}");
                    last_error = Some(err_str);
                }
            }
        }

        // Wait before reconnecting while still honoring immediate Stop.
        match out_rx.recv_timeout(RECONNECT_DELAY) {
            Ok(OutgoingCmd::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Ok(OutgoingCmd::Send(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

/// Draws 0 ms local press highlight or 60 FPS slider fill directly onto the framebuffer.
fn draw_local_interaction_overlay(
    buf: &mut [u32],
    frame_w: usize,
    frame_h: usize,
    interaction: &ActiveInteraction,
) {
    match *interaction {
        ActiveInteraction::Tap {
            rect,
            highlight_rgb565,
            inside,
            ..
        } => {
            if !inside {
                return;
            }
            let tint = unpack_rgb565(highlight_rgb565);
            let tr = (tint >> 16) & 0xFF;
            let tg = (tint >> 8) & 0xFF;
            let tb = tint & 0xFF;

            let x0 = usize::from(rect.x).min(frame_w);
            let y0 = usize::from(rect.y).min(frame_h);
            let x1 = (x0 + usize::from(rect.w)).min(frame_w);
            let y1 = (y0 + usize::from(rect.h)).min(frame_h);

            for y in y0..y1 {
                let row = y * frame_w;
                for x in x0..x1 {
                    let is_border = y == y0 || y + 1 == y1 || x == x0 || x + 1 == x1;
                    if is_border {
                        buf[row + x] = tint;
                    } else {
                        // Subtle 22% alpha blend toward highlight color (matches quiet hardware feedback).
                        let dst = buf[row + x];
                        let dr = (dst >> 16) & 0xFF;
                        let dg = (dst >> 8) & 0xFF;
                        let db = dst & 0xFF;
                        let r = (dr * 78 + tr * 22) / 100;
                        let g = (dg * 78 + tg * 22) / 100;
                        let b = (db * 78 + tb * 22) / 100;
                        buf[row + x] = (r << 16) | (g << 8) | b;
                    }
                }
            }
        }
        ActiveInteraction::Slider {
            rect,
            min,
            max,
            horizontal,
            track_rgb565,
            fill_rgb565,
            value,
            ..
        } => {
            let track_color = unpack_rgb565(track_rgb565);
            let fill_color = unpack_rgb565(fill_rgb565);
            let span = (max - min).max(1) as f32;
            let ratio = ((value - min) as f32 / span).clamp(0.0, 1.0);

            let x0 = usize::from(rect.x).min(frame_w);
            let y0 = usize::from(rect.y).min(frame_h);
            let x1 = (x0 + usize::from(rect.w)).min(frame_w);
            let y1 = (y0 + usize::from(rect.h)).min(frame_h);
            let rw = x1.saturating_sub(x0);
            let rh = y1.saturating_sub(y0);

            let fill_x1 = x0 + ((rw as f32) * ratio).round() as usize;
            let fill_y0 = y1.saturating_sub(((rh as f32) * ratio).round() as usize);

            for y in y0..y1 {
                let row = y * frame_w;
                for x in x0..x1 {
                    let filled = if horizontal { x < fill_x1 } else { y >= fill_y0 };
                    buf[row + x] = if filled { fill_color } else { track_color };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_config_reads_ws_toml() {
        let sample = r#"
[display]
width = 1024
height = 600

[sim]
ws_url = "ws://192.168.1.10:3000/ws"
"#;
        let cfg = SimConfig::from_toml_str(sample).expect("custom sim config");
        assert_eq!(cfg.screen_width, 1024);
        assert_eq!(cfg.screen_height, 600);
        assert_eq!(cfg.ws_url, "ws://192.168.1.10:3000/ws");
    }

    #[test]
    fn sim_config_rejects_non_ws_url() {
        let sample = r#"
[display]
width = 800
height = 480

[sim]
ws_url = "http://127.0.0.1:3000/api/frame.rgb565"
"#;
        assert!(SimConfig::from_toml_str(sample).is_err());
    }
}

mod calendar;
mod config;
mod controls;
mod ical;
mod render;
mod weather;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, State,
    },
    response::IntoResponse,
    routing::get,
    Router,
};
use chrono::{Timelike, Utc};
use protocol::{
    diff_dirty_rect, encode_frame_packet, extract_rect, ClientMessage, Control, FrameKind, Rect,
    ServerMessage,
};
use resvg::usvg;
use tokio::sync::{watch, RwLock};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

use crate::calendar::{spawn_calendar_poller, SharedCalendar};
use crate::config::{Config, LogFormat, LoggingConfig};
use crate::controls::{ControlState, Page, SharedControls};
use crate::render::render_dashboard;
use crate::weather::{spawn_weather_poller, SharedWeather};

const CONFIG_FILE_PATH: &str = "config.toml";
const MAX_DISPLAY_DIM: u16 = 2048;
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
const WS_PING_INTERVAL: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct AppState {
    config: Config,
    usvg_options: Arc<usvg::Options<'static>>,
    weather: SharedWeather,
    calendar: SharedCalendar,
    controls: SharedControls,
    notify_tx: watch::Sender<u64>,
}

#[tokio::main]
async fn main() {
    let config = match Config::from_toml_file(Path::new(CONFIG_FILE_PATH)) {
        Ok(cfg) => cfg,
        Err(err) => {
            init_logging(&LoggingConfig::default());
            error!(path = CONFIG_FILE_PATH, error = %err, "failed to load configuration");
            std::process::exit(1);
        }
    };

    init_logging(&config.logging);

    info!(
        path = CONFIG_FILE_PATH,
        default_width = config.screen_width,
        default_height = config.screen_height,
        default_frame_bytes = config.frame_bytes(),
        bind_addr = %config.bind_addr,
        timezone = config.timezone.name(),
        weather_poll_secs = config.weather_poll_secs,
        calendar_poll_secs = config.calendar_poll_secs,
        calendar_lookahead_days = config.calendar_lookahead_days,
        calendar_accounts = config.calendars.len(),
        log_level = %config.logging.level,
        log_format = ?config.logging.format,
        "configuration loaded"
    );

    let font_started = Instant::now();
    let mut usvg_options = usvg::Options::default();
    usvg_options.fontdb_mut().load_system_fonts();
    let font_faces = usvg_options.fontdb.len();
    info!(
        font_faces,
        duration_ms = font_started.elapsed().as_millis() as u64,
        "system fonts loaded"
    );

    let (notify_tx, _notify_rx) = watch::channel::<u64>(0);

    let weather: SharedWeather = Arc::new(RwLock::new(None));
    spawn_weather_poller(config.clone(), Arc::clone(&weather), notify_tx.clone());

    let calendar: SharedCalendar = Arc::new(RwLock::new(None));
    spawn_calendar_poller(config.clone(), Arc::clone(&calendar), notify_tx.clone());

    let controls: SharedControls = Arc::new(RwLock::new(ControlState::demo_default()));

    spawn_clock_ticker(config.timezone, notify_tx.clone());

    let state = AppState {
        config: config.clone(),
        usvg_options: Arc::new(usvg_options),
        weather,
        calendar,
        controls,
        notify_tx,
    };

    let app = Router::new()
        .route("/ws", get(ws_handler))
        .with_state(state);

    let listener = match tokio::net::TcpListener::bind(&config.bind_addr).await {
        Ok(l) => l,
        Err(err) => {
            error!(bind_addr = %config.bind_addr, error = %err, "failed to bind TCP listener");
            std::process::exit(1);
        }
    };

    info!(
        bind_addr = %config.bind_addr,
        ws_endpoint = %format!("ws://{}/ws", config.bind_addr),
        "DeskOS server listening"
    );

    if let Err(err) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
        error!(error = %err, "HTTP/WebSocket server exited with error");
        std::process::exit(1);
    }
}

fn init_logging(cfg: &LoggingConfig) {
    let default_directive = format!("server={},warn", cfg.level);
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_directive));

    match cfg.format {
        LogFormat::Compact => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_target(true)
                .compact()
                .init();
        }
        LogFormat::Json => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_target(true)
                .json()
                .init();
        }
    }
}

/// Wakes up right after each minute boundary (`:00`) so connected displays update `HH:MM` immediately.
fn spawn_clock_ticker(tz: chrono_tz::Tz, notify: watch::Sender<u64>) {
    tokio::spawn(async move {
        loop {
            let now = Utc::now().with_timezone(&tz);
            let secs_into_minute = u64::from(now.second());
            let nanos_into_sec = u64::from(now.nanosecond());
            let remaining_ms =
                (60 - secs_into_minute) * 1_000 - (nanos_into_sec / 1_000_000) + 50;
            tokio::time::sleep(Duration::from_millis(remaining_ms.max(250))).await;
            debug!(
                time = %Utc::now().with_timezone(&tz).format("%H:%M"),
                "clock minute tick"
            );
            notify.send_modify(|rev| *rev = rev.wrapping_add(1));
        }
    });
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    ConnectInfo(peer_addr): ConnectInfo<SocketAddr>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_client(socket, peer_addr, state))
}

async fn handle_ws_client(mut socket: WebSocket, peer_addr: SocketAddr, state: AppState) {
    let peer_ip = peer_addr.ip();

    // 1. Wait for ClientMessage::Hello handshake
    let (width, height, client_id) = match wait_for_hello(&mut socket).await {
        Ok(info) => info,
        Err(reason) => {
            warn!(client = %peer_ip, reason = %reason, "WebSocket handshake rejected");
            let _ = socket.send(Message::Close(None)).await;
            return;
        }
    };

    info!(
        client = %peer_ip,
        client_id = %client_id,
        width,
        height,
        "display client connected"
    );

    let mut notify_rx = state.notify_tx.subscribe();
    let mut active_page = Page::Home;
    let mut prev_frame: Option<Vec<u16>> = None;
    let mut last_controls: Option<Vec<Control>> = None;
    let mut seq: u16 = 0;

    // 2. Push initial full frame + controls
    if let Err(err) = push_frame_update(
        &mut socket,
        &state,
        peer_ip,
        &client_id,
        active_page,
        width,
        height,
        &mut prev_frame,
        &mut last_controls,
        &mut seq,
        true,
    )
    .await
    {
        warn!(client = %peer_ip, client_id = %client_id, error = %err, "failed to push initial frame");
        return;
    }

    let mut ping_ticker = tokio::time::interval(WS_PING_INTERVAL);
    ping_ticker.tick().await; // consume immediate first tick

    // 3. Event-driven loop: react to state changes, client inputs, and keepalive pings
    loop {
        tokio::select! {
            changed = notify_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                if let Err(err) = push_frame_update(
                    &mut socket,
                    &state,
                    peer_ip,
                    &client_id,
                    active_page,
                    width,
                    height,
                    &mut prev_frame,
                    &mut last_controls,
                    &mut seq,
                    false,
                ).await {
                    warn!(client = %peer_ip, client_id = %client_id, error = %err, "failed to send frame update");
                    break;
                }
            }
            maybe_msg = socket.recv() => {
                match maybe_msg {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ClientMessage>(text.as_str()) {
                            Ok(ClientMessage::Refresh) => {
                                info!(client = %peer_ip, client_id = %client_id, page = active_page.name(), "client requested full refresh");
                                if let Err(err) = push_frame_update(
                                    &mut socket,
                                    &state,
                                    peer_ip,
                                    &client_id,
                                    active_page,
                                    width,
                                    height,
                                    &mut prev_frame,
                                    &mut last_controls,
                                    &mut seq,
                                    true,
                                ).await {
                                    warn!(client = %peer_ip, client_id = %client_id, error = %err, "failed to send requested refresh");
                                    break;
                                }
                            }
                            Ok(ClientMessage::Tap { id }) => {
                                if let Some(next_page) = Page::from_nav_id(&id) {
                                    if next_page != active_page {
                                        info!(
                                            client = %peer_ip,
                                            client_id = %client_id,
                                            from = active_page.name(),
                                            to = next_page.name(),
                                            "switched display page"
                                        );
                                        active_page = next_page;
                                        if let Err(err) = push_frame_update(
                                            &mut socket,
                                            &state,
                                            peer_ip,
                                            &client_id,
                                            active_page,
                                            width,
                                            height,
                                            &mut prev_frame,
                                            &mut last_controls,
                                            &mut seq,
                                            false,
                                        ).await {
                                            warn!(client = %peer_ip, client_id = %client_id, error = %err, "failed to push page switch");
                                            break;
                                        }
                                    }
                                } else {
                                    let changed = state.controls.write().await.handle_tap(&id);
                                    info!(
                                        client = %peer_ip,
                                        client_id = %client_id,
                                        control_id = %id,
                                        changed,
                                        "handled tap event"
                                    );
                                    if changed {
                                        state.notify_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
                                    }
                                }
                            }
                            Ok(ClientMessage::Slider { id, value, is_final }) => {
                                let changed = state.controls.write().await.handle_slider(&id, value);
                                if is_final {
                                    info!(
                                        client = %peer_ip,
                                        client_id = %client_id,
                                        control_id = %id,
                                        value,
                                        changed,
                                        "handled slider release"
                                    );
                                } else {
                                    debug!(
                                        client = %peer_ip,
                                        client_id = %client_id,
                                        control_id = %id,
                                        value,
                                        changed,
                                        "handled slider drag"
                                    );
                                }
                                if changed {
                                    state.notify_tx.send_modify(|rev| *rev = rev.wrapping_add(1));
                                }
                            }
                            Ok(ClientMessage::Hello { .. }) => {
                                debug!(client = %peer_ip, client_id = %client_id, "ignoring duplicate hello");
                            }
                            Err(err) => {
                                warn!(client = %peer_ip, client_id = %client_id, error = %err, "invalid client JSON message");
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        debug!(client = %peer_ip, client_id = %client_id, "received pong");
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                    Some(Ok(Message::Binary(_))) => {
                        debug!(client = %peer_ip, client_id = %client_id, "ignoring unexpected client binary message");
                    }
                    Some(Err(err)) => {
                        debug!(client = %peer_ip, client_id = %client_id, error = %err, "WebSocket receive error");
                        break;
                    }
                }
            }
            _ = ping_ticker.tick() => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
        }
    }

    info!(client = %peer_ip, client_id = %client_id, "display client disconnected");
}

async fn wait_for_hello(socket: &mut WebSocket) -> Result<(u16, u16, String), String> {
    let recv_res = tokio::time::timeout(HELLO_TIMEOUT, async {
        while let Some(msg) = socket.recv().await {
            match msg {
                Ok(Message::Text(text)) => {
                    let parsed: ClientMessage = serde_json::from_str(text.as_str())
                        .map_err(|e| format!("invalid JSON during handshake: {e}"))?;
                    match parsed {
                        ClientMessage::Hello {
                            width,
                            height,
                            client_id,
                        } => {
                            if width == 0
                                || height == 0
                                || width > MAX_DISPLAY_DIM
                                || height > MAX_DISPLAY_DIM
                            {
                                return Err(format!(
                                    "unsupported display dimensions {width}x{height} (max {MAX_DISPLAY_DIM}x{MAX_DISPLAY_DIM})"
                                ));
                            }
                            let id = if client_id.trim().is_empty() {
                                "anonymous".to_string()
                            } else {
                                client_id.trim().to_string()
                            };
                            return Ok((width, height, id));
                        }
                        _ => return Err("expected 'hello' as first message".to_string()),
                    }
                }
                Ok(Message::Ping(payload)) => {
                    let _ = socket.send(Message::Pong(payload)).await;
                }
                Ok(Message::Close(_)) => return Err("closed before hello".to_string()),
                Ok(_) => return Err("unexpected non-text message before hello".to_string()),
                Err(e) => return Err(format!("receive error: {e}")),
            }
        }
        Err("connection closed before hello".to_string())
    })
    .await;

    match recv_res {
        Ok(res) => res,
        Err(_) => Err("timed out waiting for hello".to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
async fn push_frame_update(
    socket: &mut WebSocket,
    state: &AppState,
    peer_ip: std::net::IpAddr,
    client_id: &str,
    page: Page,
    width: u16,
    height: u16,
    prev_frame: &mut Option<Vec<u16>>,
    last_controls: &mut Option<Vec<Control>>,
    seq: &mut u16,
    force_full: bool,
) -> Result<(), String> {
    let started = Instant::now();
    let weather_snapshot = state.weather.read().await.clone();
    let calendar_snapshot = state.calendar.read().await.clone();
    let control_state = state.controls.read().await.clone();
    let now_local = Utc::now().with_timezone(&state.config.timezone);

    let (next_frame, controls) = render_dashboard(
        width,
        height,
        page,
        now_local,
        weather_snapshot.as_ref(),
        calendar_snapshot.as_ref(),
        &control_state,
        state.config.timezone,
        &state.usvg_options,
    )?;
    let render_ms = started.elapsed().as_millis() as u64;

    // Push updated control descriptors whenever they change (or on initial/full refresh).
    if force_full || last_controls.as_ref() != Some(&controls) {
        let msg = ServerMessage::Controls {
            controls: controls.clone(),
        };
        let json = serde_json::to_string(&msg)
            .map_err(|e| format!("failed to serialize controls: {e}"))?;
        socket
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| format!("failed to send controls: {e}"))?;
        *last_controls = Some(controls);
    }

    let full_rect = Rect {
        x: 0,
        y: 0,
        w: width,
        h: height,
    };

    let (kind, rect, pixels_to_send) = if force_full || prev_frame.is_none() {
        (FrameKind::Full, full_rect, next_frame.clone())
    } else if let Some(prev) = prev_frame.as_deref() {
        match diff_dirty_rect(prev, &next_frame, width, height) {
            Some(dirty) => (FrameKind::Patch, dirty, extract_rect(&next_frame, width, dirty)),
            None => {
                debug!(
                    client = %peer_ip,
                    client_id = %client_id,
                    render_ms,
                    "frame unchanged; skipping push"
                );
                return Ok(());
            }
        }
    } else {
        (FrameKind::Full, full_rect, next_frame.clone())
    };

    *seq = seq.wrapping_add(1);
    let raw_bytes = pixels_to_send.len() * 2;
    let (packet, encoding) = encode_frame_packet(kind, rect, *seq, &pixels_to_send);
    let wire_bytes = packet.len();
    let ratio = if wire_bytes > 0 {
        (raw_bytes as f64) / (wire_bytes as f64)
    } else {
        1.0
    };

    socket
        .send(Message::Binary(packet.into()))
        .await
        .map_err(|e| format!("failed to send binary frame: {e}"))?;

    *prev_frame = Some(next_frame);

    info!(
        client = %peer_ip,
        client_id = %client_id,
        page = page.name(),
        seq = *seq,
        kind = ?kind,
        encoding = ?encoding,
        rect = %format!("{}x{}@{},{}", rect.w, rect.h, rect.x, rect.y),
        raw_bytes,
        wire_bytes,
        compression_ratio = %format!("{ratio:.1}x"),
        render_ms,
        "pushed display frame"
    );

    Ok(())
}

use std::fmt::Write as _;

use chrono::DateTime;
use chrono_tz::Tz;
use protocol::{pack_rgb565, Control, Rect};
use resvg::{tiny_skia, usvg};

use crate::calendar::CalendarSnapshot;
use crate::controls::{ControlState, Page};
use crate::ical::CalendarEvent;
use crate::weather::{HourlyForecast, WeatherSnapshot};

const SANS_STACK: &str =
    "Avenir Next, Helvetica Neue, Arial, DejaVu Sans, Liberation Sans, sans-serif";
const MONO_STACK: &str = "SF Mono, Menlo, DejaVu Sans Mono, Liberation Mono, monospace";

// Neutral dark graphite ramp (quiet matte hardware chrome)
const BG_SIDEBAR: &str = "#0F0F10";
const BG_CANVAS: &str = "#141415";
const BG_CARD: &str = "#19191B";
const BG_RAISED: &str = "#232325";
const BG_RAIL: &str = "#161618";
const TEXT_PRIMARY: &str = "#EDEDED";
const TEXT_SECONDARY: &str = "#A1A1A6";
const TEXT_MUTED: &str = "#85858B";

// Warm instrument amber accent + muted rain series color (chart only)
const ACCENT_AMBER: &str = "#E5A03D";
const SERIES_RAIN: &str = "#6FA8DC";

pub fn render_dashboard(
    width: u16,
    height: u16,
    page: Page,
    now_local: DateTime<Tz>,
    weather: Option<&WeatherSnapshot>,
    calendar: Option<&CalendarSnapshot>,
    control_state: &ControlState,
    tz: Tz,
    options: &usvg::Options<'_>,
) -> Result<(Vec<u16>, Vec<Control>), String> {
    let (svg, controls) = build_dashboard_svg(
        u32::from(width),
        u32::from(height),
        page,
        now_local,
        weather,
        calendar,
        control_state,
        tz,
    );
    let pixels = render_svg_to_rgb565_pixels(&svg, u32::from(width), u32::from(height), options)?;
    Ok((pixels, controls))
}

#[allow(clippy::too_many_arguments)]
fn build_dashboard_svg(
    width: u32,
    height: u32,
    page: Page,
    now_local: DateTime<Tz>,
    weather: Option<&WeatherSnapshot>,
    calendar: Option<&CalendarSnapshot>,
    control_state: &ControlState,
    tz: Tz,
) -> (String, Vec<Control>) {
    let time_str = now_local.format("%H:%M").to_string();
    let date_str = now_local.format("%a, %d %b").to_string();
    let location_label = escape_xml(&format_location_from_tz(tz));

    let (temp_str, condition_str, current_code, high_low_str, rain_str, wind_str) =
        match weather {
            Some(w) => {
                let high = w
                    .temp_max_c
                    .map(|v| format!("{:.0}°", v.round()))
                    .unwrap_or_else(|| "–".to_string());
                let low = w
                    .temp_min_c
                    .map(|v| format!("{:.0}°", v.round()))
                    .unwrap_or_else(|| "–".to_string());
                (
                    format!("{:.0}°", w.temperature_c.round()),
                    escape_xml(w.condition_label()),
                    Some(w.weather_code),
                    format!("{high} / {low}"),
                    w.precip_prob_max
                        .map(|p| format!("{p}%"))
                        .unwrap_or_else(|| "–".to_string()),
                    format!("{:.0} km/h", w.wind_speed_kmh.round()),
                )
            }
            None => (
                "–°".to_string(),
                "Updating weather".to_string(),
                None,
                "– / –".to_string(),
                "–".to_string(),
                "–".to_string(),
            ),
        };

    let hourly: &[HourlyForecast] = weather.map(|w| w.hourly.as_slice()).unwrap_or(&[]);

    // Responsive 4px-grid geometry anchored to configured width and height
    // (256px sidebar / 544px main area at 800x480, fills any aspect ratio cleanly).
    let w = width as f32;
    let h = height as f32;
    let sx = w / 800.0;
    let sy = h / 480.0;
    let s = sx.min(sy);

    // Left column (256px at 800w)
    let left_w = snap4(w * 0.32);
    let left_pad = snap4(24.0 * sx);
    let left_x_end = left_w - left_pad;

    let clock_y = snap4(76.0 * sy);
    let date_y = snap4(104.0 * sy);
    let left_div1_y = snap4(128.0 * sy);

    let temp_y = snap4(204.0 * sy);
    let cond_row_y = snap4(236.0 * sy);
    let cond_icon_cx = left_pad + (9.0 * s).round();
    let cond_icon_cy = cond_row_y - (5.0 * s).round();
    let cond_text_x = left_pad + snap4(28.0 * s).max(20.0);
    let left_div2_y = snap4(264.0 * sy);

    // Three equal 40px hairline stat rows (264..384 at 480h)
    let row_h = snap4(40.0 * sy);
    let row1_text_y = left_div2_y + snap4(24.0 * sy);
    let row1_div_y = left_div2_y + row_h;
    let row2_text_y = row1_div_y + snap4(24.0 * sy);
    let row2_div_y = row1_div_y + row_h;
    let row3_text_y = row2_div_y + snap4(24.0 * sy);
    let row3_div_y = row2_div_y + row_h;

    // Bottom margin aligned across both columns (y = 456 at 480h)
    let bottom_y = h - snap4(24.0 * sy);
    let mut controls = Vec::new();

    // Bottom-left segmented navigation rail in free sidebar space (y = 408..456 at 480h)
    let nav_h = snap4(48.0 * sy).max(36.0);
    let nav_y = bottom_y - nav_h;
    let nav_w = (left_x_end - left_pad).max(1.0);
    let nav_svg = render_sidebar_nav(left_pad, nav_y, nav_w, nav_h, sx, sy, s, page, &mut controls);

    // Right column (544px at 800w, 24px outer padding -> 496px content width, full height 24..456)
    let right_pad = snap4(24.0 * sx);
    let right_x = left_w + right_pad;
    let right_x_end = w - right_pad;
    let right_inner_w = (right_x_end - right_x).max(1.0);
    let top_y = snap4(24.0 * sy);
    let full_right_h = (bottom_y - top_y).max(snap4(200.0 * sy));

    let events: &[CalendarEvent] = calendar.map(|c| c.events.as_slice()).unwrap_or(&[]);

    let right_content_svg = match page {
        Page::Home => {
            // Schedule card (y = 24..192, height 168 at 480h -> up to 4 grouped event rows)
            let sched_h = snap4(168.0 * sy);
            let schedule_svg = render_schedule_card(
                right_x,
                top_y,
                right_inner_w,
                sched_h,
                sx,
                sy,
                s,
                now_local,
                events,
            );

            // Hero moment: Next 12 hours chart card (y = 208..456, height 248 at 480h)
            let card_gap = snap4(16.0 * sy);
            let hourly_y = top_y + sched_h + card_gap;
            let hourly_h = (bottom_y - hourly_y).max(snap4(160.0 * sy));
            let hourly_svg = render_hourly_chart_card(
                right_x,
                hourly_y,
                right_inner_w,
                hourly_h,
                sx,
                sy,
                s,
                hourly,
            );
            format!("{schedule_svg}\n{hourly_svg}")
        }
        Page::Controls => render_controls_page(
            right_x,
            top_y,
            right_inner_w,
            full_right_h,
            sx,
            sy,
            s,
            control_state,
            &mut controls,
        ),
        Page::Schedule => render_full_schedule_page(
            right_x,
            top_y,
            right_inner_w,
            full_right_h,
            sx,
            sy,
            s,
            now_local,
            events,
        ),
    };

    // Disciplined type scale (weights 400 and 500 only; >= 11px floor)
    let fs_display = (56.0 * s).round().max(24.0);
    let fs_body = (15.0 * s).round().max(11.0);
    let fs_label = (13.0 * s).round().max(11.0);
    let fs_meta = (12.0 * s).round().max(11.0);

    let current_icon_svg = match current_code {
        Some(code) => render_weather_line_icon(code, cond_icon_cx, cond_icon_cy, 1.12 * s, TEXT_SECONDARY),
        None => render_sync_line_icon(cond_icon_cx, cond_icon_cy, 1.0 * s, TEXT_MUTED),
    };

    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">
  <defs>
    <linearGradient id="tempArea" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" stop-color="{ACCENT_AMBER}" stop-opacity="0.16"/>
      <stop offset="100%" stop-color="{ACCENT_AMBER}" stop-opacity="0.0"/>
    </linearGradient>
  </defs>

  <!-- Quiet neutral matte canvas -->
  <rect width="{width}" height="{height}" fill="{BG_CANVAS}"/>

  <!-- Left instrument column -->
  <rect x="0" y="0" width="{left_w}" height="{height}" fill="{BG_SIDEBAR}"/>
  <line x1="{left_w}" y1="0" x2="{left_w}" y2="{height}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>

  <!-- Time, date & location -->
  <text x="{left_pad}" y="{clock_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_display}" font-weight="400" letter-spacing="-1.5">{time_str}</text>
  <text x="{left_pad}" y="{date_y}" fill="{TEXT_SECONDARY}" font-family="{SANS_STACK}" font-size="{fs_body}" font-weight="400">{date_str}</text>
  <text x="{left_x_end}" y="{date_y}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{location_label}</text>

  <line x1="{left_pad}" y1="{left_div1_y}" x2="{left_x_end}" y2="{left_div1_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>

  <!-- Current weather reading -->
  <text x="{left_pad}" y="{temp_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_display}" font-weight="400" letter-spacing="-1.5">{temp_str}</text>
  {current_icon_svg}
  <text x="{cond_text_x}" y="{cond_row_y}" fill="{TEXT_SECONDARY}" font-family="{SANS_STACK}" font-size="{fs_body}" font-weight="400">{condition_str}</text>

  <line x1="{left_pad}" y1="{left_div2_y}" x2="{left_x_end}" y2="{left_div2_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>

  <!-- Tabular weather metrics -->
  <text x="{left_pad}" y="{row1_text_y}" fill="{TEXT_MUTED}" font-family="{SANS_STACK}" font-size="{fs_label}" font-weight="400">High / Low</text>
  <text x="{left_x_end}" y="{row1_text_y}" fill="{TEXT_PRIMARY}" font-family="{MONO_STACK}" font-size="{fs_label}" font-weight="400" text-anchor="end">{high_low_str}</text>
  <line x1="{left_pad}" y1="{row1_div_y}" x2="{left_x_end}" y2="{row1_div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>

  <text x="{left_pad}" y="{row2_text_y}" fill="{TEXT_MUTED}" font-family="{SANS_STACK}" font-size="{fs_label}" font-weight="400">Rain</text>
  <text x="{left_x_end}" y="{row2_text_y}" fill="{TEXT_PRIMARY}" font-family="{MONO_STACK}" font-size="{fs_label}" font-weight="400" text-anchor="end">{rain_str}</text>
  <line x1="{left_pad}" y1="{row2_div_y}" x2="{left_x_end}" y2="{row2_div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>

  <text x="{left_pad}" y="{row3_text_y}" fill="{TEXT_MUTED}" font-family="{SANS_STACK}" font-size="{fs_label}" font-weight="400">Wind</text>
  <text x="{left_x_end}" y="{row3_text_y}" fill="{TEXT_PRIMARY}" font-family="{MONO_STACK}" font-size="{fs_label}" font-weight="400" text-anchor="end">{wind_str}</text>
  <line x1="{left_pad}" y1="{row3_div_y}" x2="{left_x_end}" y2="{row3_div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>

  <!-- Bottom-left segmented page navigation -->
{nav_svg}

  <!-- Active page content -->
{right_content_svg}
</svg>"##
    );

    (svg, controls)
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar_nav(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    sx: f32,
    sy: f32,
    s: f32,
    active_page: Page,
    controls: &mut Vec<Control>,
) -> String {
    let mut out = String::with_capacity(1536);

    let r_outer = snap4(10.0 * s).max(6.0);
    let pad = (4.0 * s).round().max(2.0);
    let r_inner = (r_outer - pad).max(4.0);
    let gap = (4.0 * sx).round().max(2.0);

    let _ = writeln!(
        out,
        r##"  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r_outer}" fill="{BG_RAIL}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>"##
    );

    let items: [(Page, &str, &str); 3] = [
        (Page::Home, "nav:home", "Home"),
        (Page::Controls, "nav:controls", "Controls"),
        (Page::Schedule, "nav:schedule", "Agenda"),
    ];

    let btn_w = ((w - 2.0 * pad - 2.0 * gap) / 3.0).floor().max(1.0);
    let btn_h = (h - 2.0 * pad).max(1.0);
    let fs_nav = (11.0 * s).round().max(10.0);
    let highlight = pack_rgb565(0x3A, 0x3A, 0x3E);

    for (idx, (page, nav_id, label)) in items.iter().enumerate() {
        let bx = x + pad + (idx as f32) * (btn_w + gap);
        let by = y + pad;
        let cx = bx + (btn_w * 0.5).round();
        let is_active = *page == active_page;

        if is_active {
            let ind_w = (16.0 * sx).round().max(10.0);
            let ind_x = cx - (ind_w * 0.5).round();
            let ind_y = by + (2.0 * sy).round();
            let _ = writeln!(
                out,
                r##"  <rect x="{bx}" y="{by}" width="{btn_w}" height="{btn_h}" rx="{r_inner}" fill="{BG_RAISED}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.09" stroke-width="1"/>
  <rect x="{ind_x}" y="{ind_y}" width="{ind_w}" height="2" rx="1" fill="{ACCENT_AMBER}"/>"##
            );
        }

        let fg = if is_active { TEXT_PRIMARY } else { TEXT_MUTED };
        let icon_cy = by + (btn_h * 0.38).round();
        let label_y = by + (btn_h * 0.84).round();
        let icon_scale = (0.82 * s).max(0.55);

        let icon_svg = match page {
            Page::Home => render_home_line_icon(cx, icon_cy, icon_scale, fg),
            Page::Controls => render_sliders_line_icon(cx, icon_cy, icon_scale, fg),
            Page::Schedule => render_calendar_line_icon(cx, icon_cy, icon_scale, fg),
        };

        let _ = writeln!(
            out,
            r##"  {icon_svg}
  <text x="{cx}" y="{label_y}" fill="{fg}" font-family="{SANS_STACK}" font-size="{fs_nav}" font-weight="{wt}" text-anchor="middle">{label}</text>"##,
            wt = if is_active { "500" } else { "400" },
        );

        controls.push(Control::Tap {
            id: (*nav_id).to_string(),
            rect: Rect {
                x: bx.round().max(0.0) as u16,
                y: by.round().max(0.0) as u16,
                w: btn_w.round().max(1.0) as u16,
                h: btn_h.round().max(1.0) as u16,
            },
            highlight_rgb565: highlight,
        });
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn render_controls_page(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    sx: f32,
    sy: f32,
    s: f32,
    state: &ControlState,
    controls: &mut Vec<Control>,
) -> String {
    let mut out = String::with_capacity(4096);

    let r_card = snap4(12.0 * s).max(8.0);
    let pad_x = snap4(20.0 * sx);
    let in_x = x + pad_x;
    let in_x_end = x + w - pad_x;
    let in_w = (in_x_end - in_x).max(1.0);

    let fs_title = (14.0 * s).round().max(11.0);
    let fs_body = (15.0 * s).round().max(11.0);
    let fs_label = (13.0 * s).round().max(11.0);
    let fs_meta = (12.0 * s).round().max(11.0);

    let card_gap = snap4(16.0 * sy);
    let scenes_h = snap4(104.0 * sy);
    let lights_h = (h - scenes_h - card_gap).max(snap4(180.0 * sy));
    let lights_title_y = y + snap4(28.0 * sy);
    let lights_div_y = y + snap4(40.0 * sy);

    let on_count = state.lights.iter().filter(|l| l.is_on).count();
    let lights_meta = if state.is_demo {
        format!("{on_count} of {} on · Demo", state.lights.len())
    } else {
        format!("{on_count} of {} on", state.lights.len())
    };

    let _ = writeln!(
        out,
        r##"  <!-- Lights control card -->
  <rect x="{x}" y="{y}" width="{w}" height="{lights_h}" rx="{r_card}" fill="{BG_CARD}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>
  <text x="{in_x}" y="{lights_title_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="500">Lights</text>
  <text x="{in_x_end}" y="{lights_title_y}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{lights_meta}</text>
  <line x1="{in_x}" y1="{lights_div_y}" x2="{in_x_end}" y2="{lights_div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
    );

    let light_count = state.lights.len().max(1);
    let body_top = lights_div_y + snap4(8.0 * sy);
    let body_h = (y + lights_h - body_top - snap4(8.0 * sy)).max(1.0);
    let row_h = (body_h / (light_count as f32)).floor();

    let tap_highlight = pack_rgb565(0x3A, 0x3A, 0x3E);
    let track_rgb565 = pack_rgb565(0x26, 0x26, 0x29);
    let fill_on_rgb565 = pack_rgb565(0xE5, 0xA0, 0x3D);
    let fill_off_rgb565 = pack_rgb565(0x48, 0x48, 0x4D);

    for (idx, light) in state.lights.iter().enumerate() {
        let row_y = body_top + (idx as f32) * row_h;
        if idx > 0 {
            let _ = writeln!(
                out,
                r##"  <line x1="{in_x}" y1="{row_y}" x2="{in_x_end}" y2="{row_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
            );
        }

        // Top half of light row: clickable power toggle
        let toggle_h = (row_h * 0.52).round().max(24.0);
        let text_y = row_y + (toggle_h * 0.64).round();
        let dot_r = (4.0 * s).clamp(3.0, 5.0);
        let dot_cx = in_x + dot_r;
        let dot_cy = text_y - (4.5 * s).round();
        let dot_fill = if light.is_on { ACCENT_AMBER } else { "#3A3A3E" };
        let name_x = in_x + snap4(18.0 * sx).max(14.0);
        let name_color = if light.is_on { TEXT_PRIMARY } else { TEXT_SECONDARY };
        let pill_w = snap4(72.0 * sx).max(52.0);
        let pill_h = snap4(26.0 * sy).max(20.0);
        let pill_x = in_x_end - pill_w;
        let pill_y = text_y - (pill_h * 0.68).round();
        let pill_fill = if light.is_on { BG_RAISED } else { BG_CANVAS };
        let pill_text = if light.is_on {
            format!("{}%", light.brightness)
        } else {
            "Off".to_string()
        };
        let pill_text_color = if light.is_on { TEXT_PRIMARY } else { TEXT_MUTED };
        let pill_cx = pill_x + (pill_w * 0.5).round();

        let _ = writeln!(
            out,
            r##"  <circle cx="{dot_cx:.1}" cy="{dot_cy:.1}" r="{dot_r:.1}" fill="{dot_fill}"/>
  <text x="{name_x}" y="{text_y}" fill="{name_color}" font-family="{SANS_STACK}" font-size="{fs_body}" font-weight="400">{name}</text>
  <rect x="{pill_x}" y="{pill_y}" width="{pill_w}" height="{pill_h}" rx="6" fill="{pill_fill}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.09" stroke-width="1"/>
  <text x="{pill_cx}" y="{text_y}" fill="{pill_text_color}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="middle">{pill_text}</text>"##,
            name = escape_xml(&light.name),
        );

        controls.push(Control::Tap {
            id: format!("toggle:{}", light.id),
            rect: Rect {
                x: in_x.round().max(0.0) as u16,
                y: row_y.round().max(0.0) as u16,
                w: in_w.round().max(1.0) as u16,
                h: toggle_h.round().max(1.0) as u16,
            },
            highlight_rgb565: tap_highlight,
        });

        // Bottom half of light row: 60 FPS draggable brightness slider
        let bar_h = snap4(14.0 * sy).max(10.0);
        let bar_y = row_y + toggle_h + ((row_h - toggle_h - bar_h) * 0.45).round();
        let ratio = if light.is_on {
            f32::from(light.brightness) / 100.0
        } else {
            0.0
        };
        let fill_w = (in_w * ratio).round().clamp(0.0, in_w);
        let fill_hex = if light.is_on { ACCENT_AMBER } else { "#48484D" };

        let _ = writeln!(
            out,
            r##"  <rect x="{in_x}" y="{bar_y}" width="{in_w}" height="{bar_h}" rx="4" fill="#262629"/>"##
        );
        if fill_w > 0.0 {
            let _ = writeln!(
                out,
                r##"  <rect x="{in_x}" y="{bar_y}" width="{fill_w}" height="{bar_h}" rx="4" fill="{fill_hex}"/>"##
            );
        }

        controls.push(Control::Slider {
            id: format!("slider:{}", light.id),
            rect: Rect {
                x: in_x.round().max(0.0) as u16,
                y: bar_y.round().max(0.0) as u16,
                w: in_w.round().max(1.0) as u16,
                h: bar_h.round().max(1.0) as u16,
            },
            min: 0,
            max: 100,
            value: i32::from(if light.is_on { light.brightness } else { 0 }),
            horizontal: true,
            track_rgb565,
            fill_rgb565: if light.is_on {
                fill_on_rgb565
            } else {
                fill_off_rgb565
            },
        });
    }

    // Bottom Scenes card
    let scenes_y = y + lights_h + card_gap;
    let scenes_title_y = scenes_y + snap4(26.0 * sy);
    let scenes_btn_y = scenes_y + snap4(44.0 * sy);
    let scenes_btn_h = (scenes_y + scenes_h - scenes_btn_y - snap4(16.0 * sy)).max(28.0);
    let scene_gap = snap4(12.0 * sx);
    let scene_count = state.scenes.len().max(1);
    let scene_w = ((in_w - (scene_count as f32 - 1.0) * scene_gap) / (scene_count as f32))
        .floor()
        .max(1.0);
    let r_btn = snap4(8.0 * s).max(4.0);

    let _ = writeln!(
        out,
        r##"  <!-- Scenes card -->
  <rect x="{x}" y="{scenes_y}" width="{w}" height="{scenes_h}" rx="{r_card}" fill="{BG_CARD}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>
  <text x="{in_x}" y="{scenes_title_y}" fill="{TEXT_SECONDARY}" font-family="{SANS_STACK}" font-size="{fs_label}" font-weight="500">Scenes</text>"##
    );

    for (idx, scene) in state.scenes.iter().enumerate() {
        let bx = in_x + (idx as f32) * (scene_w + scene_gap);
        let cx = bx + (scene_w * 0.5).round();
        let ty = scenes_btn_y + (scenes_btn_h * 0.62).round();
        let is_active = state.active_scene.as_deref() == Some(scene.id.as_str());
        let bg = if is_active { BG_RAISED } else { BG_CANVAS };
        let fg = if is_active { TEXT_PRIMARY } else { TEXT_SECONDARY };

        let _ = writeln!(
            out,
            r##"  <rect x="{bx}" y="{scenes_btn_y}" width="{scene_w}" height="{scenes_btn_h}" rx="{r_btn}" fill="{bg}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.09" stroke-width="1"/>"##
        );
        if is_active {
            let dot_x = bx + snap4(14.0 * sx);
            let dot_y = scenes_btn_y + (scenes_btn_h * 0.5).round();
            let _ = writeln!(
                out,
                r##"  <circle cx="{dot_x}" cy="{dot_y}" r="3" fill="{ACCENT_AMBER}"/>"##
            );
        }
        let _ = writeln!(
            out,
            r##"  <text x="{cx}" y="{ty}" fill="{fg}" font-family="{SANS_STACK}" font-size="{fs_label}" font-weight="{wt}" text-anchor="middle">{name}</text>"##,
            wt = if is_active { "500" } else { "400" },
            name = escape_xml(&scene.name),
        );

        controls.push(Control::Tap {
            id: format!("scene:{}", scene.id),
            rect: Rect {
                x: bx.round().max(0.0) as u16,
                y: scenes_btn_y.round().max(0.0) as u16,
                w: scene_w.round().max(1.0) as u16,
                h: scenes_btn_h.round().max(1.0) as u16,
            },
            highlight_rgb565: tap_highlight,
        });
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn render_full_schedule_page(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    sx: f32,
    sy: f32,
    s: f32,
    now_local: DateTime<Tz>,
    events: &[CalendarEvent],
) -> String {
    let mut out = String::with_capacity(4096);

    let r_card = snap4(12.0 * s).max(8.0);
    let pad_x = snap4(20.0 * sx);
    let in_x = x + pad_x;
    let in_x_end = x + w - pad_x;
    let title_y = y + snap4(28.0 * sy);
    let div_y = y + snap4(40.0 * sy);

    let fs_title = (14.0 * s).round().max(11.0);
    let fs_row = (13.0 * s).round().max(11.0);
    let fs_meta = (12.0 * s).round().max(11.0);

    let max_rows: usize = 11;
    let visible: Vec<&CalendarEvent> = events
        .iter()
        .filter(|ev| {
            if ev.all_day {
                (ev.end - chrono::Duration::seconds(1)).date_naive() >= now_local.date_naive()
            } else {
                ev.end > now_local
            }
        })
        .collect();

    let header_meta = if visible.is_empty() {
        "Upcoming".to_string()
    } else if visible.len() > max_rows {
        format!("Showing {max_rows} of {}", visible.len())
    } else {
        format!("{} upcoming", visible.len())
    };

    let _ = writeln!(
        out,
        r##"  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r_card}" fill="{BG_CARD}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>
  <text x="{in_x}" y="{title_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="500">Schedule</text>
  <text x="{in_x_end}" y="{title_y}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{header_meta}</text>
  <line x1="{in_x}" y1="{div_y}" x2="{in_x_end}" y2="{div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
    );

    if visible.is_empty() {
        let body_cy = div_y + ((y + h - div_y) * 0.5).round();
        let cx = x + (w * 0.5).round();
        let icon_svg = render_calendar_line_icon(cx, body_cy - snap4(16.0 * sy), 1.15 * s, TEXT_MUTED);
        let _ = writeln!(
            out,
            r##"  {icon_svg}
  <text x="{cx}" y="{ty}" fill="{TEXT_MUTED}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="400" text-anchor="middle">No upcoming events</text>"##,
            ty = body_cy + snap4(12.0 * sy),
        );
        return out;
    }

    let today = now_local.date_naive();
    let tomorrow = today + chrono::Duration::days(1);

    let body_top = div_y + snap4(8.0 * sy);
    let body_h = (y + h - body_top - snap4(8.0 * sy)).max(1.0);
    let row_h = (body_h / (max_rows as f32)).floor().max(24.0);

    let day_col_x = in_x;
    let time_col_x = in_x + snap4(76.0 * sx);
    let title_col_x = in_x + snap4(172.0 * sx);
    let cal_col_w = snap4(76.0 * sx);
    let title_avail_px = (in_x_end - title_col_x - cal_col_w).max(40.0);
    let max_title_chars = ((title_avail_px / (7.6 * s)).floor() as usize).max(8);

    let mut prev_day_group: Option<chrono::NaiveDate> = None;

    for (idx, ev) in visible.iter().take(max_rows).enumerate() {
        let row_top = body_top + (idx as f32) * row_h;
        let text_y = row_top + (row_h * 0.65).round();

        let display_date = if ev.all_day && ev.start.date_naive() < today {
            today
        } else {
            ev.start.date_naive()
        };

        let is_new_day = prev_day_group != Some(display_date);
        if is_new_day && idx > 0 {
            let sep_y = row_top.round();
            let _ = writeln!(
                out,
                r##"  <line x1="{in_x}" y1="{sep_y}" x2="{in_x_end}" y2="{sep_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
            );
        }

        if is_new_day {
            let day_label = if display_date == today {
                "Today".to_string()
            } else if display_date == tomorrow {
                "Tomorrow".to_string()
            } else {
                display_date.format("%a %d").to_string()
            };
            let day_color = if display_date == today {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            };
            let _ = writeln!(
                out,
                r##"  <text x="{day_col_x}" y="{text_y}" fill="{day_color}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400">{day_label}</text>"##
            );
            prev_day_group = Some(display_date);
        }

        let is_ongoing = !ev.all_day && ev.start <= now_local && ev.end > now_local;
        let time_label = if ev.all_day {
            "All day".to_string()
        } else {
            format!("{}–{}", ev.start.format("%H:%M"), ev.end.format("%H:%M"))
        };
        let time_color = if is_ongoing {
            ACCENT_AMBER
        } else {
            TEXT_SECONDARY
        };
        let summary_text = escape_xml(&truncate_text(&ev.summary, max_title_chars));
        let cal_name = escape_xml(&truncate_text(&ev.calendar_name, 10));

        let _ = writeln!(
            out,
            r##"  <text x="{time_col_x}" y="{text_y}" fill="{time_color}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400">{time_label}</text>
  <text x="{title_col_x}" y="{text_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_row}" font-weight="400">{summary_text}</text>
  <text x="{in_x_end}" y="{text_y}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{cal_name}</text>"##
        );
    }

    out
}

#[allow(clippy::too_many_arguments)]
fn render_schedule_card(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    sx: f32,
    sy: f32,
    s: f32,
    now_local: DateTime<Tz>,
    events: &[CalendarEvent],
) -> String {
    let mut out = String::with_capacity(2048);

    let r_card = snap4(12.0 * s).max(8.0);
    let pad_x = snap4(20.0 * sx);
    let in_x = x + pad_x;
    let in_x_end = x + w - pad_x;
    let title_y = y + snap4(28.0 * sy);
    let div_y = y + snap4(40.0 * sy);

    let fs_title = (14.0 * s).round().max(11.0);
    let fs_row = (13.0 * s).round().max(11.0);
    let fs_meta = (12.0 * s).round().max(11.0);

    let max_rows: usize = 4;
    let visible: Vec<&CalendarEvent> = events
        .iter()
        .filter(|ev| {
            if ev.all_day {
                (ev.end - chrono::Duration::seconds(1)).date_naive() >= now_local.date_naive()
            } else {
                ev.end > now_local
            }
        })
        .collect();

    let header_meta = if visible.is_empty() {
        "Today".to_string()
    } else if visible.len() > max_rows {
        format!("+{} more", visible.len() - max_rows)
    } else {
        format!("{} upcoming", visible.len())
    };

    let _ = writeln!(
        out,
        r##"  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r_card}" fill="{BG_CARD}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>
  <text x="{in_x}" y="{title_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="500">Schedule</text>
  <text x="{in_x_end}" y="{title_y}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{header_meta}</text>
  <line x1="{in_x}" y1="{div_y}" x2="{in_x_end}" y2="{div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
    );

    if visible.is_empty() {
        let body_cy = div_y + ((y + h - div_y) * 0.5).round();
        let icon_cx = in_x + (8.0 * s).round();
        let empty_x = in_x + snap4(28.0 * s).max(20.0);
        let empty_y = body_cy + (5.0 * s).round();
        let icon_svg = render_calendar_line_icon(icon_cx, body_cy, 1.0 * s, TEXT_MUTED);
        let _ = writeln!(
            out,
            r##"  {icon_svg}
  <text x="{empty_x}" y="{empty_y}" fill="{TEXT_MUTED}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="400">No events scheduled</text>"##
        );
        return out;
    }

    let today = now_local.date_naive();
    let tomorrow = today + chrono::Duration::days(1);

    let body_top = div_y + snap4(8.0 * sy);
    let body_h = (y + h - body_top - snap4(8.0 * sy)).max(1.0);
    let row_h = (body_h / (max_rows as f32)).floor();

    let day_col_x = in_x;
    let time_col_x = in_x + snap4(76.0 * sx);
    let title_col_x = in_x + snap4(144.0 * sx);
    let title_avail_px = (in_x_end - title_col_x).max(40.0);
    let max_title_chars = ((title_avail_px / (7.6 * s)).floor() as usize).max(8);

    let mut prev_day_group: Option<chrono::NaiveDate> = None;

    for (idx, ev) in visible.iter().take(max_rows).enumerate() {
        let row_top = body_top + (idx as f32) * row_h;
        let text_y = row_top + (row_h * 0.66).round();

        // Group multi-day all-day events starting before today under "Today".
        let display_date = if ev.all_day && ev.start.date_naive() < today {
            today
        } else {
            ev.start.date_naive()
        };

        let is_new_day = prev_day_group != Some(display_date);
        if is_new_day && idx > 0 {
            let sep_y = row_top.round();
            let _ = writeln!(
                out,
                r##"  <line x1="{in_x}" y1="{sep_y}" x2="{in_x_end}" y2="{sep_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
            );
        }

        if is_new_day {
            let day_label = if display_date == today {
                "Today".to_string()
            } else if display_date == tomorrow {
                "Tomorrow".to_string()
            } else {
                display_date.format("%a %d").to_string()
            };
            let day_color = if display_date == today {
                TEXT_SECONDARY
            } else {
                TEXT_MUTED
            };
            let _ = writeln!(
                out,
                r##"  <text x="{day_col_x}" y="{text_y}" fill="{day_color}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400">{day_label}</text>"##
            );
            prev_day_group = Some(display_date);
        }

        let is_ongoing = !ev.all_day && ev.start <= now_local && ev.end > now_local;
        let time_label = if ev.all_day {
            "All day".to_string()
        } else {
            ev.start.format("%H:%M").to_string()
        };
        let time_color = if is_ongoing {
            ACCENT_AMBER
        } else {
            TEXT_SECONDARY
        };
        let summary_text = escape_xml(&truncate_text(&ev.summary, max_title_chars));

        let _ = writeln!(
            out,
            r##"  <text x="{time_col_x}" y="{text_y}" fill="{time_color}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400">{time_label}</text>
  <text x="{title_col_x}" y="{text_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_row}" font-weight="400">{summary_text}</text>"##
        );
    }

    out
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = trimmed.chars().take(keep).collect();
    out.push('…');
    out
}

#[allow(clippy::too_many_arguments)]
fn render_hourly_chart_card(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    sx: f32,
    sy: f32,
    s: f32,
    hourly: &[HourlyForecast],
) -> String {
    let mut out = String::with_capacity(6144);

    let r_card = snap4(12.0 * s).max(8.0);
    let pad_x = snap4(20.0 * sx);
    let in_x = x + pad_x;
    let in_x_end = x + w - pad_x;
    let title_y = y + snap4(28.0 * sy);
    let div_y = y + snap4(40.0 * sy);

    let fs_title = (14.0 * s).round().max(11.0);
    let fs_meta = (12.0 * s).round().max(11.0);
    let fs_axis = (11.0 * s).round().max(11.0);

    let _ = writeln!(
        out,
        r##"  <rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r_card}" fill="{BG_CARD}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>
  <text x="{in_x}" y="{title_y}" fill="{TEXT_PRIMARY}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="500">Next 12 hours</text>"##
    );

    if hourly.is_empty() {
        let cx = x + (w * 0.5).round();
        let cy = div_y + ((y + h - div_y) * 0.5).round();
        let _ = writeln!(
            out,
            r##"  <line x1="{in_x}" y1="{div_y}" x2="{in_x_end}" y2="{div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>
  <text x="{cx}" y="{cy}" fill="{TEXT_MUTED}" font-family="{SANS_STACK}" font-size="{fs_title}" font-weight="400" text-anchor="middle">Waiting for forecast data</text>"##
        );
        return out;
    }

    // Compute 12-hour min/max temperature for header range & even-step Y-axis bounds
    let mut min_t = f64::INFINITY;
    let mut max_t = f64::NEG_INFINITY;
    let mut has_rain = false;
    for slot in hourly {
        if slot.temperature_c < min_t {
            min_t = slot.temperature_c;
        }
        if slot.temperature_c > max_t {
            max_t = slot.temperature_c;
        }
        if slot.precip_prob.unwrap_or(0) > 0 {
            has_rain = true;
        }
    }
    let (axis_min, axis_mid, axis_max) = compute_temp_axis_bounds(min_t, max_t);
    let axis_span = (axis_max - axis_min).max(2.0);
    let range_text = format!("{:.0}° – {:.0}°", min_t.round(), max_t.round());

    // Quiet inline series legend on card header right (char-aware dot spacing)
    let dot_r = (3.0 * s).clamp(2.0, 3.5);
    let dot_cy = title_y - (4.0 * s).round();
    let char_w = 7.3 * s;
    let range_w = (range_text.chars().count() as f32 * char_w).round();
    let dot_gap = (10.0 * s).round();
    if has_rain {
        let rain_lbl_x = in_x_end;
        let rain_w = (4.0 * char_w).round();
        let rain_dot_x = rain_lbl_x - rain_w - dot_gap;
        let temp_lbl_x = rain_dot_x - snap4(20.0 * sx);
        let temp_dot_x = temp_lbl_x - range_w - dot_gap;
        let _ = writeln!(
            out,
            r##"  <circle cx="{temp_dot_x}" cy="{dot_cy}" r="{dot_r:.1}" fill="{ACCENT_AMBER}"/>
  <text x="{temp_lbl_x}" y="{title_y}" fill="{TEXT_SECONDARY}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{range_text}</text>
  <circle cx="{rain_dot_x}" cy="{dot_cy}" r="{dot_r:.1}" fill="{SERIES_RAIN}"/>
  <text x="{rain_lbl_x}" y="{title_y}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">Rain</text>"##
        );
    } else {
        let temp_dot_x = in_x_end - range_w - dot_gap;
        let _ = writeln!(
            out,
            r##"  <circle cx="{temp_dot_x}" cy="{dot_cy}" r="{dot_r:.1}" fill="{ACCENT_AMBER}"/>
  <text x="{in_x_end}" y="{title_y}" fill="{TEXT_SECONDARY}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="400" text-anchor="end">{range_text}</text>"##
        );
    }

    let _ = writeln!(
        out,
        r##"  <line x1="{in_x}" y1="{div_y}" x2="{in_x_end}" y2="{div_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##
    );

    // Chart band coordinates with a clean left Y-axis label gutter (4px-aligned at 800x480)
    let count = hourly.len();
    let yaxis_x_end = in_x + snap4(24.0 * sx);
    let plot_x = yaxis_x_end + snap4(8.0 * sx);
    let plot_w = (in_x_end - plot_x).max(1.0);
    let col_w = plot_w / (count as f32);

    let icon_cy = y + snap4(60.0 * sy);
    let temp_y = y + snap4(88.0 * sy);
    let curve_top = y + snap4(104.0 * sy);
    let curve_bottom = y + snap4(164.0 * sy);
    let curve_mid = ((curve_top + curve_bottom) * 0.5).round();

    let rain_base_y = y + snap4(192.0 * sy);
    let rain_max_h = snap4(18.0 * sy).max(8.0);
    let rain_bar_w = (4.0 * sx).clamp(3.0, 8.0).round();
    let rain_lbl_y = y + snap4(208.0 * sy);

    let axis_y = y + snap4(220.0 * sy);
    let hour_y = y + snap4(238.0 * sy);

    // Y-axis temperature ticks & quiet horizontal guide hairlines
    let y_lbl_nudge = (3.5 * s).round();
    let _ = writeln!(
        out,
        r##"  <text x="{yaxis_x_end}" y="{yt}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_axis}" font-weight="400" text-anchor="end">{max_lbl:.0}°</text>
  <line x1="{plot_x}" y1="{curve_top}" x2="{in_x_end}" y2="{curve_top}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.05" stroke-width="1"/>
  <text x="{yaxis_x_end}" y="{ym}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_axis}" font-weight="400" text-anchor="end">{mid_lbl:.0}°</text>
  <line x1="{plot_x}" y1="{curve_mid}" x2="{in_x_end}" y2="{curve_mid}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.05" stroke-width="1"/>
  <text x="{yaxis_x_end}" y="{yb}" fill="{TEXT_MUTED}" font-family="{MONO_STACK}" font-size="{fs_axis}" font-weight="400" text-anchor="end">{min_lbl:.0}°</text>
  <line x1="{plot_x}" y1="{curve_bottom}" x2="{in_x_end}" y2="{curve_bottom}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.06" stroke-width="1"/>"##,
        yt = curve_top + y_lbl_nudge,
        ym = curve_mid + y_lbl_nudge,
        yb = curve_bottom + y_lbl_nudge,
        max_lbl = axis_max,
        mid_lbl = axis_mid,
        min_lbl = axis_min,
    );

    // Compute (cx, cy) curve points mapped directly against the labeled Y-axis scale
    let mut points: Vec<(f32, f32)> = Vec::with_capacity(count);
    for (idx, slot) in hourly.iter().enumerate() {
        let cx = plot_x + col_w * (idx as f32 + 0.5);
        let norm = ((slot.temperature_c - axis_min) / axis_span).clamp(0.0, 1.0) as f32;
        let py = curve_bottom - norm * (curve_bottom - curve_top);
        points.push((cx, py));
    }

    // Subtle day-boundary rule before 00 (midnight rollover)
    for (idx, slot) in hourly.iter().enumerate() {
        if slot.is_midnight && idx > 0 {
            let split_x = plot_x + col_w * (idx as f32);
            let _ = writeln!(
                out,
                r##"  <line x1="{split_x:.1}" y1="{y1}" x2="{split_x:.1}" y2="{axis_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.12" stroke-width="1" stroke-dasharray="2 3"/>"##,
                y1 = div_y + snap4(8.0 * sy),
            );
        }
    }

    // Smooth Catmull-Rom cubic Bezier temperature curve + subtle vertical wash
    if points.len() >= 2 {
        let curve_d = build_smooth_curve_path(&points, curve_top, curve_bottom);
        let first_x = points[0].0;
        let last_x = points[points.len() - 1].0;
        let area_d = format!("{curve_d} L {last_x:.1},{curve_bottom:.1} L {first_x:.1},{curve_bottom:.1} Z");
        let stroke_w = (2.0 * s).clamp(1.5, 2.8);

        let _ = writeln!(
            out,
            r##"  <path d="{area_d}" fill="url(#tempArea)"/>
  <path d="{curve_d}" fill="none" stroke="{ACCENT_AMBER}" stroke-width="{stroke_w:.1}" stroke-linecap="round" stroke-linejoin="round"/>"##
        );
    }

    // Signature precision time-axis hairline aligned to the plot area
    let _ = writeln!(
        out,
        r##"  <line x1="{plot_x}" y1="{axis_y}" x2="{in_x_end}" y2="{axis_y}" stroke="{TEXT_PRIMARY}" stroke-opacity="0.08" stroke-width="1"/>"##
    );

    // Per-hour icons, temperature figures, curve nodes, precipitation markers & axis ticks
    let icon_scale = (0.95 * s).max(0.6);
    for (idx, slot) in hourly.iter().enumerate() {
        let (cx, py) = points[idx];
        let hour_label = slot.hour_label.trim_end_matches('h');
        let temp_label = format!("{:.0}°", slot.temperature_c.round());

        // Icons in quiet monochrome secondary/muted tone
        let icon_color = if slot.is_current {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        let icon_svg =
            render_weather_line_icon(slot.weather_code, cx, icon_cy, icon_scale, icon_color);

        let temp_color = if slot.is_current {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        let temp_weight = if slot.is_current { "500" } else { "400" };

        // Curve node: highlighted amber marker on current hour, subtle points across the rest
        let (node_r, node_fill, node_stroke, node_sw) = if slot.is_current {
            ((3.5 * s).clamp(2.5, 4.5), ACCENT_AMBER, BG_CARD, 1.5)
        } else {
            ((2.0 * s).clamp(1.5, 3.0), ACCENT_AMBER, BG_CARD, 1.0)
        };

        let _ = writeln!(
            out,
            r##"  {icon_svg}
  <text x="{cx:.1}" y="{temp_y}" fill="{temp_color}" font-family="{MONO_STACK}" font-size="{fs_meta}" font-weight="{temp_weight}" text-anchor="middle">{temp_label}</text>
  <circle cx="{cx:.1}" cy="{py:.1}" r="{node_r:.1}" fill="{node_fill}" stroke="{node_stroke}" stroke-width="{node_sw:.1}"/>"##
        );

        // Precipitation bar + % only when rain is expected (> 0%) so dry hours stay calm
        let precip = slot.precip_prob.unwrap_or(0);
        if precip > 0 {
            let bar_h = ((f32::from(precip) / 100.0) * rain_max_h).max(3.0 * sy);
            let bar_x = cx - rain_bar_w * 0.5;
            let bar_y = rain_base_y - bar_h;
            let bar_opacity = if precip >= 50 { "0.95" } else { "0.60" };
            let _ = writeln!(
                out,
                r##"  <rect x="{bar_x:.1}" y="{bar_y:.1}" width="{rain_bar_w}" height="{bar_h:.1}" rx="1.5" fill="{SERIES_RAIN}" fill-opacity="{bar_opacity}"/>
  <text x="{cx:.1}" y="{rain_lbl_y}" fill="{SERIES_RAIN}" font-family="{MONO_STACK}" font-size="{fs_axis}" font-weight="400" text-anchor="middle">{precip}%</text>"##
            );
        }

        // Precision time-axis tick mark + tabular hour (or "Now" for the current hour)
        let (tick_h, tick_color, tick_opacity, hour_color) = if slot.is_current {
            ((6.0 * sy).round(), ACCENT_AMBER, "1.0", TEXT_PRIMARY)
        } else if slot.is_midnight {
            ((6.0 * sy).round(), TEXT_PRIMARY, "0.45", TEXT_PRIMARY)
        } else {
            ((4.0 * sy).round(), TEXT_PRIMARY, "0.20", TEXT_MUTED)
        };

        let _ = writeln!(
            out,
            r##"  <line x1="{cx:.1}" y1="{axis_y}" x2="{cx:.1}" y2="{tick_y2}" stroke="{tick_color}" stroke-opacity="{tick_opacity}" stroke-width="1"/>
  <text x="{cx:.1}" y="{hour_y}" fill="{hour_color}" font-family="{MONO_STACK}" font-size="{fs_axis}" font-weight="400" text-anchor="middle">{hour}</text>"##,
            tick_y2 = axis_y + tick_h,
            hour = escape_xml(hour_label),
        );
    }

    out
}

fn compute_temp_axis_bounds(min_t: f64, max_t: f64) -> (f64, f64, f64) {
    let mut lo = min_t.floor();
    let mut hi = max_t.ceil();
    if hi - lo < 2.0 {
        lo -= 1.0;
        hi = lo + 2.0;
    } else if ((hi - lo) as i64) % 2 != 0 {
        hi += 1.0;
    }
    let mid = (lo + hi) * 0.5;
    (lo, mid, hi)
}

fn build_smooth_curve_path(points: &[(f32, f32)], min_y: f32, max_y: f32) -> String {
    let mut d = format!("M {:.1},{:.1}", points[0].0, points[0].1);
    let n = points.len();
    for i in 0..(n - 1) {
        let p0 = if i == 0 { points[0] } else { points[i - 1] };
        let p1 = points[i];
        let p2 = points[i + 1];
        let p3 = if i + 2 < n { points[i + 2] } else { points[n - 1] };

        let cp1x = p1.0 + (p2.0 - p0.0) / 6.0;
        let cp1y = (p1.1 + (p2.1 - p0.1) / 6.0).clamp(min_y, max_y);
        let cp2x = p2.0 - (p3.0 - p1.0) / 6.0;
        let cp2y = (p2.1 - (p3.1 - p1.1) / 6.0).clamp(min_y, max_y);

        let _ = write!(
            d,
            " C {cp1x:.1},{cp1y:.1} {cp2x:.1},{cp2y:.1} {:.1},{:.1}",
            p2.0, p2.1
        );
    }
    d
}

/// Uniform monochrome 1.5px-stroke line icon set (16px optical box centered at 0,0).
fn render_weather_line_icon(code: u8, cx: f32, cy: f32, scale: f32, color: &str) -> String {
    let body = match code {
        // Clear / Mainly clear: crisp line sun
        0 | 1 => {
            r##"<circle cx="0" cy="0" r="3.4"/>
    <line x1="0" y1="-7.2" x2="0" y2="-5.4"/>
    <line x1="0" y1="5.4" x2="0" y2="7.2"/>
    <line x1="-7.2" y1="0" x2="-5.4" y2="0"/>
    <line x1="5.4" y1="0" x2="7.2" y2="0"/>
    <line x1="-5.1" y1="-5.1" x2="-3.8" y2="-3.8"/>
    <line x1="3.8" y1="3.8" x2="5.1" y2="5.1"/>
    <line x1="-5.1" y1="5.1" x2="-3.8" y2="3.8"/>
    <line x1="3.8" y1="-3.8" x2="5.1" y2="-5.1"/>"##
        }
        // Partly cloudy: sun arc + cloud outline
        2 => {
            r##"<path d="M1.2,-3.2 A3.0,3.0 0 1,1 5.6,-0.2"/>
    <line x1="3.2" y1="-7.0" x2="3.2" y2="-5.6"/>
    <line x1="6.4" y1="-5.6" x2="5.4" y2="-4.6"/>
    <line x1="7.6" y1="-2.4" x2="6.2" y2="-2.4"/>
    <path d="M-5.2,4.4 L3.8,4.4 C5.4,4.4 6.5,3.4 6.5,2.0 C6.5,0.7 5.5,-0.3 4.2,-0.4 C3.8,-2.4 2.0,-3.8 -0.1,-3.8 C-2.4,-3.8 -4.2,-2.2 -4.5,0.0 C-5.9,0.2 -7.0,1.2 -7.0,2.5 C-7.0,3.6 -6.2,4.4 -5.2,4.4 Z"/>"##
        }
        // Overcast: single cloud outline
        3 => {
            r##"<path d="M-5.4,3.8 L4.6,3.8 C6.2,3.8 7.3,2.7 7.3,1.2 C7.3,-0.1 6.3,-1.2 4.9,-1.3 C4.4,-3.4 2.5,-4.8 0.3,-4.8 C-2.0,-4.8 -3.9,-3.2 -4.2,-0.9 C-5.8,-0.7 -7.0,0.4 -7.0,1.9 C-7.0,3.0 -6.3,3.8 -5.4,3.8 Z"/>"##
        }
        // Fog: three calm horizontal strokes
        45 | 48 => {
            r##"<line x1="-6.5" y1="-3.2" x2="6.5" y2="-3.2"/>
    <line x1="-4.5" y1="0.4" x2="6.5" y2="0.4"/>
    <line x1="-6.5" y1="4.0" x2="4.0" y2="4.0"/>"##
        }
        // Drizzle / Rain / Showers: cloud outline + 3 diagonal drops
        51..=67 | 80..=82 => {
            r##"<path d="M-5.2,1.2 L4.4,1.2 C5.8,1.2 6.8,0.2 6.8,-1.0 C6.8,-2.2 5.9,-3.1 4.7,-3.2 C4.2,-5.0 2.6,-6.2 0.6,-6.2 C-1.4,-6.2 -3.2,-4.8 -3.5,-2.8 C-4.9,-2.6 -6.1,-1.5 -6.1,-0.3 C-6.1,0.6 -5.7,1.2 -5.2,1.2 Z"/>
    <line x1="-3.0" y1="3.6" x2="-4.0" y2="6.6"/>
    <line x1="0.6" y1="3.6" x2="-0.4" y2="6.6"/>
    <line x1="4.2" y1="3.6" x2="3.2" y2="6.6"/>"##
        }
        // Snow: cloud outline + 3 crisp ticks
        71..=77 | 85 | 86 => {
            r##"<path d="M-5.2,1.2 L4.4,1.2 C5.8,1.2 6.8,0.2 6.8,-1.0 C6.8,-2.2 5.9,-3.1 4.7,-3.2 C4.2,-5.0 2.6,-6.2 0.6,-6.2 C-1.4,-6.2 -3.2,-4.8 -3.5,-2.8 C-4.9,-2.6 -6.1,-1.5 -6.1,-0.3 C-6.1,0.6 -5.7,1.2 -5.2,1.2 Z"/>
    <line x1="-3.4" y1="4.4" x2="-3.4" y2="6.0"/>
    <line x1="0.4" y1="5.0" x2="0.4" y2="6.6"/>
    <line x1="4.2" y1="4.4" x2="4.2" y2="6.0"/>"##
        }
        // Thunderstorm: cloud outline + line bolt
        95..=99 => {
            r##"<path d="M-5.2,1.0 L4.4,1.0 C5.8,1.0 6.8,0.0 6.8,-1.2 C6.8,-2.4 5.9,-3.3 4.7,-3.4 C4.2,-5.2 2.6,-6.4 0.6,-6.4 C-1.4,-6.4 -3.2,-5.0 -3.5,-3.0 C-4.9,-2.8 -6.1,-1.7 -6.1,-0.5 C-6.1,0.4 -5.7,1.0 -5.2,1.0 Z"/>
    <polyline points="0.8,1.2 -1.6,4.6 1.0,4.6 -0.8,7.6"/>"##
        }
        _ => r##"<circle cx="0" cy="0" r="3.4"/>"##,
    };

    format!(
        r##"<g transform="translate({cx:.1},{cy:.1}) scale({scale:.2})" fill="none" stroke="{color}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">{body}</g>"##
    )
}

fn render_calendar_line_icon(cx: f32, cy: f32, scale: f32, color: &str) -> String {
    format!(
        r##"<g transform="translate({cx:.1},{cy:.1}) scale({scale:.2})" fill="none" stroke="{color}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
    <rect x="-6.5" y="-5.5" width="13" height="12" rx="2"/>
    <line x1="-6.5" y1="-1.5" x2="6.5" y2="-1.5"/>
    <line x1="-3" y1="-7.5" x2="-3" y2="-4.2"/>
    <line x1="3" y1="-7.5" x2="3" y2="-4.2"/>
  </g>"##
    )
}

fn render_home_line_icon(cx: f32, cy: f32, scale: f32, color: &str) -> String {
    format!(
        r##"<g transform="translate({cx:.1},{cy:.1}) scale({scale:.2})" fill="none" stroke="{color}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
    <path d="M-6.5,-0.5 L0,-6.5 L6.5,-0.5"/>
    <path d="M-4.8,-1.8 L-4.8,6.2 L4.8,6.2 L4.8,-1.8"/>
  </g>"##
    )
}

fn render_sliders_line_icon(cx: f32, cy: f32, scale: f32, color: &str) -> String {
    format!(
        r##"<g transform="translate({cx:.1},{cy:.1}) scale({scale:.2})" fill="none" stroke="{color}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
    <line x1="-6.5" y1="-3.5" x2="6.5" y2="-3.5"/>
    <circle cx="2.0" cy="-3.5" r="2.0" fill="{BG_SIDEBAR}"/>
    <line x1="-6.5" y1="3.5" x2="6.5" y2="3.5"/>
    <circle cx="-2.0" cy="3.5" r="2.0" fill="{BG_SIDEBAR}"/>
  </g>"##
    )
}

fn render_sync_line_icon(cx: f32, cy: f32, scale: f32, color: &str) -> String {
    format!(
        r##"<g transform="translate({cx:.1},{cy:.1}) scale({scale:.2})" fill="none" stroke="{color}" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
    <circle cx="0" cy="0" r="5.5" stroke-dasharray="18 8"/>
  </g>"##
    )
}

fn format_location_from_tz(tz: Tz) -> String {
    tz.name()
        .rsplit('/')
        .next()
        .unwrap_or(tz.name())
        .replace('_', " ")
}

#[inline]
fn snap4(v: f32) -> f32 {
    (v / 4.0).round() * 4.0
}

fn render_svg_to_rgb565_pixels(
    svg: &str,
    width: u32,
    height: u32,
    options: &usvg::Options<'_>,
) -> Result<Vec<u16>, String> {
    let tree = usvg::Tree::from_str(svg, options).map_err(|e| format!("SVG parse error: {e}"))?;

    let mut pixmap = tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| format!("Failed to allocate {width}x{height} pixmap"))?;

    resvg::render(&tree, tiny_skia::Transform::default(), &mut pixmap.as_mut());

    let rgba = pixmap.data();
    let mut out = Vec::with_capacity(rgba.len() / 4);
    for px in rgba.chunks_exact(4) {
        out.push(pack_rgb565(px[0], px[1], px[2]));
    }
    Ok(out)
}

fn escape_xml(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn sample_hourly() -> Vec<HourlyForecast> {
        let codes = [2, 2, 3, 61, 63, 80, 3, 2, 1, 0, 0, 1];
        let temps = [9.2, 10.1, 10.8, 10.4, 9.5, 8.6, 7.9, 7.2, 6.8, 6.4, 6.1, 6.5];
        let precips = [0, 10, 20, 65, 80, 45, 15, 0, 0, 0, 0, 0];
        codes
            .iter()
            .enumerate()
            .map(|(i, &code)| {
                if i == 0 {
                    HourlyForecast {
                        hour_label: "Now".to_string(),
                        is_current: true,
                        is_midnight: false,
                        temperature_c: temps[i],
                        weather_code: code,
                        precip_prob: Some(precips[i]),
                    }
                } else {
                    let hour = (14 + i) % 24;
                    HourlyForecast {
                        hour_label: format!("{hour:02}"),
                        is_current: false,
                        is_midnight: hour == 0,
                        temperature_c: temps[i],
                        weather_code: code,
                        precip_prob: Some(precips[i]),
                    }
                }
            })
            .collect()
    }

    #[test]
    fn formats_friendly_location_from_timezone() {
        let london: Tz = "Europe/London".parse().unwrap();
        let ny: Tz = "America/New_York".parse().unwrap();
        assert_eq!(format_location_from_tz(london), "London");
        assert_eq!(format_location_from_tz(ny), "New York");
    }

    #[test]
    fn computes_even_integer_temperature_axis_bounds() {
        assert_eq!(compute_temp_axis_bounds(6.1, 10.8), (6.0, 9.0, 12.0));
        assert_eq!(compute_temp_axis_bounds(8.0, 8.0), (7.0, 8.0, 9.0));
        assert_eq!(compute_temp_axis_bounds(-2.4, 1.2), (-3.0, 0.0, 3.0));
    }

    #[test]
    fn renders_default_and_wide_custom_dimensions_with_12h_forecast() {
        let mut opts = usvg::Options::default();
        opts.fontdb_mut().load_system_fonts();
        let tz: Tz = "Europe/London".parse().unwrap();
        let now = Utc
            .with_ymd_and_hms(2026, 12, 24, 14, 30, 0)
            .unwrap()
            .with_timezone(&tz);

        let snap = WeatherSnapshot {
            temperature_c: 9.2,
            weather_code: 2,
            wind_speed_kmh: 12.6,
            temp_max_c: Some(11.4),
            temp_min_c: Some(5.1),
            precip_prob_max: Some(80),
            hourly: sample_hourly(),
            updated_at: Utc.with_ymd_and_hms(2026, 12, 24, 14, 15, 0).unwrap(),
        };

        let cal_snap = CalendarSnapshot {
            events: vec![
                CalendarEvent {
                    uid: "ev-1".to_string(),
                    summary: "Design review".to_string(),
                    calendar_name: "Work".to_string(),
                    start: now - chrono::Duration::minutes(15),
                    end: now + chrono::Duration::minutes(45),
                    all_day: false,
                },
                CalendarEvent {
                    uid: "ev-2".to_string(),
                    summary: "Pick up parcel from post office".to_string(),
                    calendar_name: "Personal".to_string(),
                    start: now + chrono::Duration::hours(2),
                    end: now + chrono::Duration::hours(3),
                    all_day: false,
                },
                CalendarEvent {
                    uid: "ev-3".to_string(),
                    summary: "Christmas Day".to_string(),
                    calendar_name: "Personal".to_string(),
                    start: tz.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap(),
                    end: tz.with_ymd_and_hms(2026, 12, 26, 0, 0, 0).unwrap(),
                    all_day: true,
                },
            ],
            updated_at: Utc.with_ymd_and_hms(2026, 12, 24, 14, 15, 0).unwrap(),
        };

        let ctrl_state = ControlState::demo_default();

        // Home page: emits the 3 bottom-left navigation controls
        let (pixels_800, home_controls) = render_dashboard(
            800,
            480,
            Page::Home,
            now,
            Some(&snap),
            Some(&cal_snap),
            &ctrl_state,
            tz,
            &opts,
        )
        .expect("800x480 home render failed");
        assert_eq!(pixels_800.len(), 800 * 480);
        assert_eq!(home_controls.len(), 3);

        // Controls page: emits 3 nav controls + 3 toggles + 3 sliders + 3 scenes = 12 controls
        let (pixels_ctrl, ctrl_controls) = render_dashboard(
            800,
            480,
            Page::Controls,
            now,
            Some(&snap),
            Some(&cal_snap),
            &ctrl_state,
            tz,
            &opts,
        )
        .expect("800x480 controls render failed");
        assert_eq!(pixels_ctrl.len(), 800 * 480);
        assert_eq!(ctrl_controls.len(), 12);

        // Full Schedule page
        let (pixels_sched, sched_controls) = render_dashboard(
            800,
            480,
            Page::Schedule,
            now,
            Some(&snap),
            Some(&cal_snap),
            &ctrl_state,
            tz,
            &opts,
        )
        .expect("800x480 schedule render failed");
        assert_eq!(pixels_sched.len(), 800 * 480);
        assert_eq!(sched_controls.len(), 3);

        // Wide non-5:3 resolution: verify layout fills across the full configured width.
        let wide_w = 1200u16;
        let wide_h = 480u16;
        let (pixels_wide, _) = render_dashboard(
            wide_w,
            wide_h,
            Page::Home,
            now,
            Some(&snap),
            Some(&cal_snap),
            &ctrl_state,
            tz,
            &opts,
        )
        .expect("1200x480 render failed");
        assert_eq!(pixels_wide.len(), usize::from(wide_w) * usize::from(wide_h));

        // Left column fills up to 1200 * 0.32 = 384px with BG_SIDEBAR (#0F0F10).
        let left_px = pixels_wide[10 * usize::from(wide_w) + 340];
        assert_eq!(left_px, pack_rgb565(0x0F, 0x0F, 0x10));

        // Right-hand 12-hour forecast card spans near right edge; pixel at (1140, 260) is inside BG_CARD (#19191B).
        let right_px = pixels_wide[260 * usize::from(wide_w) + 1140];
        assert_eq!(right_px, pack_rgb565(0x19, 0x19, 0x1B));
    }
}

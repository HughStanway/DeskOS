use serde::{Deserialize, Serialize};

pub const HEADER_LEN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

impl Rect {
    pub fn contains(&self, px: u16, py: u16) -> bool {
        let x2 = self.x.saturating_add(self.w);
        let y2 = self.y.saturating_add(self.h);
        px >= self.x && px < x2 && py >= self.y && py < y2
    }

    pub fn pixel_count(&self) -> usize {
        usize::from(self.w) * usize::from(self.h)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    Full = 1,
    Patch = 2,
}

impl FrameKind {
    pub fn from_u8(val: u8) -> Result<Self, String> {
        match val {
            1 => Ok(Self::Full),
            2 => Ok(Self::Patch),
            other => Err(format!("unknown frame kind byte: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PixelEncoding {
    RawRgb565Le = 0,
    RleRgb565 = 1,
}

impl PixelEncoding {
    pub fn from_u8(val: u8) -> Result<Self, String> {
        match val {
            0 => Ok(Self::RawRgb565Le),
            1 => Ok(Self::RleRgb565),
            other => Err(format!("unknown pixel encoding byte: {other}")),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub kind: FrameKind,
    pub encoding: PixelEncoding,
    pub rect: Rect,
    pub seq: u16,
}

impl FrameHeader {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0] = self.kind as u8;
        out[1] = self.encoding as u8;
        out[2..4].copy_from_slice(&self.rect.x.to_le_bytes());
        out[4..6].copy_from_slice(&self.rect.y.to_le_bytes());
        out[6..8].copy_from_slice(&self.rect.w.to_le_bytes());
        out[8..10].copy_from_slice(&self.rect.h.to_le_bytes());
        out[10..12].copy_from_slice(&self.seq.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < HEADER_LEN {
            return Err(format!(
                "frame packet too short: got {} bytes, need at least {HEADER_LEN}",
                bytes.len()
            ));
        }

        Ok(Self {
            kind: FrameKind::from_u8(bytes[0])?,
            encoding: PixelEncoding::from_u8(bytes[1])?,
            rect: Rect {
                x: u16::from_le_bytes([bytes[2], bytes[3]]),
                y: u16::from_le_bytes([bytes[4], bytes[5]]),
                w: u16::from_le_bytes([bytes[6], bytes[7]]),
                h: u16::from_le_bytes([bytes[8], bytes[9]]),
            },
            seq: u16::from_le_bytes([bytes[10], bytes[11]]),
        })
    }
}

/// Control-plane messages sent from client (`sim` / ESP32) to server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Hello {
        width: u16,
        height: u16,
        client_id: String,
    },
    Refresh,
    Tap {
        id: String,
    },
    Slider {
        id: String,
        value: i32,
        #[serde(rename = "final")]
        is_final: bool,
    },
}

/// Control-plane messages sent from server to client (`sim` / ESP32).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Controls { controls: Vec<Control> },
}

/// Interactive UI region descriptor rendered locally at 0 ms latency during press/drag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Control {
    Tap {
        id: String,
        rect: Rect,
        highlight_rgb565: u16,
    },
    Slider {
        id: String,
        rect: Rect,
        min: i32,
        max: i32,
        value: i32,
        horizontal: bool,
        track_rgb565: u16,
        fill_rgb565: u16,
    },
}

impl Control {
    pub fn id(&self) -> &str {
        match self {
            Control::Tap { id, .. } | Control::Slider { id, .. } => id,
        }
    }

    pub fn rect(&self) -> Rect {
        match *self {
            Control::Tap { rect, .. } | Control::Slider { rect, .. } => rect,
        }
    }

    pub fn hit_test(&self, px: u16, py: u16) -> bool {
        self.rect().contains(px, py)
    }
}

/// Maps a pointer coordinate `(px, py)` onto a slider's `[min, max]` integer range.
pub fn slider_value_for_pos(
    rect: Rect,
    min: i32,
    max: i32,
    horizontal: bool,
    px: u16,
    py: u16,
) -> i32 {
    if max <= min {
        return min;
    }

    let ratio = if horizontal {
        let span = f32::from(rect.w.saturating_sub(1).max(1));
        let offset = f32::from(px.saturating_sub(rect.x)).clamp(0.0, span);
        offset / span
    } else {
        let span = f32::from(rect.h.saturating_sub(1).max(1));
        let offset = f32::from(py.saturating_sub(rect.y)).clamp(0.0, span);
        1.0 - (offset / span)
    };

    let scaled = (min as f32) + ratio * ((max - min) as f32);
    (scaled.round() as i32).clamp(min, max)
}

#[inline]
pub fn pack_rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((u16::from(r) >> 3) << 11) | ((u16::from(g) >> 2) << 5) | (u16::from(b) >> 3)
}

#[inline]
pub fn unpack_rgb565(pixel: u16) -> u32 {
    let r5 = u32::from((pixel >> 11) & 0x1F);
    let g6 = u32::from((pixel >> 5) & 0x3F);
    let b5 = u32::from(pixel & 0x1F);

    let r = (r5 << 3) | (r5 >> 2);
    let g = (g6 << 2) | (g6 >> 4);
    let b = (b5 << 3) | (b5 >> 2);

    (r << 16) | (g << 8) | b
}

/// Finds the minimal changed bounding rectangle between two `width * height` RGB565 framebuffers.
/// Returns `None` if the frames are pixel-identical.
pub fn diff_dirty_rect(prev: &[u16], next: &[u16], width: u16, height: u16) -> Option<Rect> {
    let w = usize::from(width);
    let h = usize::from(height);
    if prev.len() != w * h || next.len() != w * h || w == 0 || h == 0 {
        return Some(Rect {
            x: 0,
            y: 0,
            w: width,
            h: height,
        });
    }

    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut changed = false;

    for y in 0..h {
        let row_start = y * w;
        let p_row = &prev[row_start..row_start + w];
        let n_row = &next[row_start..row_start + w];
        if p_row == n_row {
            continue;
        }

        changed = true;
        if y < min_y {
            min_y = y;
        }
        max_y = y;

        // Scan inward from left and right edges of this changed row.
        let mut lx = 0;
        while lx < w && p_row[lx] == n_row[lx] {
            lx += 1;
        }
        let mut rx = w - 1;
        while rx > lx && p_row[rx] == n_row[rx] {
            rx -= 1;
        }

        if lx < min_x {
            min_x = lx;
        }
        if rx > max_x {
            max_x = rx;
        }
    }

    if !changed {
        return None;
    }

    Some(Rect {
        x: min_x as u16,
        y: min_y as u16,
        w: (max_x - min_x + 1) as u16,
        h: (max_y - min_y + 1) as u16,
    })
}

/// Copies a sub-rectangle out of a `frame_w`-wide RGB565 framebuffer in row-major order.
pub fn extract_rect(frame: &[u16], frame_w: u16, rect: Rect) -> Vec<u16> {
    let fw = usize::from(frame_w);
    let rx = usize::from(rect.x);
    let ry = usize::from(rect.y);
    let rw = usize::from(rect.w);
    let rh = usize::from(rect.h);

    let mut out = Vec::with_capacity(rw * rh);
    for row in ry..(ry + rh) {
        let start = row * fw + rx;
        out.extend_from_slice(&frame[start..start + rw]);
    }
    out
}

/// PackBits-style Run-Length Encoding over `u16` RGB565 pixels (little-endian).
/// - Control byte `0..=127` (`b & 0x80 == 0`): repeat the next `u16` pixel `b + 1` times.
/// - Control byte `128..=255` (`b & 0x80 != 0`): copy `(b & 0x7F) + 1` literal `u16` pixels.
pub fn encode_rle_rgb565(pixels: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() / 2);
    let n = pixels.len();
    let mut i = 0;

    while i < n {
        // Check for a run of >= 2 identical pixels.
        let mut run_len = 1usize;
        while i + run_len < n && run_len < 128 && pixels[i + run_len] == pixels[i] {
            run_len += 1;
        }

        if run_len >= 2 {
            out.push((run_len - 1) as u8);
            out.extend_from_slice(&pixels[i].to_le_bytes());
            i += run_len;
        } else {
            // Accumulate literal pixels until we hit a run of >= 2 identical pixels or reach 128.
            let lit_start = i;
            let mut lit_len = 1usize;
            while lit_start + lit_len < n && lit_len < 128 {
                let pos = lit_start + lit_len;
                if pos + 1 < n && pixels[pos] == pixels[pos + 1] {
                    break;
                }
                lit_len += 1;
            }
            out.push(0x80 | ((lit_len - 1) as u8));
            for &px in &pixels[lit_start..lit_start + lit_len] {
                out.extend_from_slice(&px.to_le_bytes());
            }
            i += lit_len;
        }
    }

    out
}

/// Encodes a full frame or dirty-rect patch into a complete binary WebSocket packet.
/// Automatically selects RLE when smaller than raw RGB565 LE, otherwise sends raw.
pub fn encode_frame_packet(
    kind: FrameKind,
    rect: Rect,
    seq: u16,
    pixels: &[u16],
) -> (Vec<u8>, PixelEncoding) {
    let raw_bytes = pixels.len() * 2;
    let rle = encode_rle_rgb565(pixels);

    if rle.len() < raw_bytes {
        let header = FrameHeader {
            kind,
            encoding: PixelEncoding::RleRgb565,
            rect,
            seq,
        };
        let mut packet = Vec::with_capacity(HEADER_LEN + rle.len());
        packet.extend_from_slice(&header.encode());
        packet.extend_from_slice(&rle);
        (packet, PixelEncoding::RleRgb565)
    } else {
        let header = FrameHeader {
            kind,
            encoding: PixelEncoding::RawRgb565Le,
            rect,
            seq,
        };
        let mut packet = Vec::with_capacity(HEADER_LEN + raw_bytes);
        packet.extend_from_slice(&header.encode());
        for &px in pixels {
            packet.extend_from_slice(&px.to_le_bytes());
        }
        (packet, PixelEncoding::RawRgb565Le)
    }
}

/// Decodes a binary frame/patch packet directly into a `frame_w * frame_h` `0x00RRGGBB` framebuffer.
pub fn decode_frame_packet_into(
    packet: &[u8],
    target_argb: &mut [u32],
    frame_w: usize,
    frame_h: usize,
) -> Result<FrameHeader, String> {
    let header = FrameHeader::decode(packet)?;
    let rx = usize::from(header.rect.x);
    let ry = usize::from(header.rect.y);
    let rw = usize::from(header.rect.w);
    let rh = usize::from(header.rect.h);

    if target_argb.len() != frame_w * frame_h {
        return Err(format!(
            "framebuffer length mismatch: got {}, expected {}",
            target_argb.len(),
            frame_w * frame_h
        ));
    }
    if rw == 0 || rh == 0 || rx + rw > frame_w || ry + rh > frame_h {
        return Err(format!(
            "rect ({rx},{ry} {rw}x{rh}) out of bounds for {frame_w}x{frame_h} framebuffer"
        ));
    }

    let expected_pixels = rw * rh;
    let payload = &packet[HEADER_LEN..];
    let mut written = 0usize;

    match header.encoding {
        PixelEncoding::RawRgb565Le => {
            if payload.len() != expected_pixels * 2 {
                return Err(format!(
                    "raw payload length mismatch: got {} bytes, expected {}",
                    payload.len(),
                    expected_pixels * 2
                ));
            }
            for pair in payload.chunks_exact(2) {
                let px = u16::from_le_bytes([pair[0], pair[1]]);
                let dst = (ry + written / rw) * frame_w + (rx + written % rw);
                target_argb[dst] = unpack_rgb565(px);
                written += 1;
            }
        }
        PixelEncoding::RleRgb565 => {
            let mut pos = 0usize;
            while pos < payload.len() {
                let ctrl = payload[pos];
                pos += 1;
                if (ctrl & 0x80) == 0 {
                    let run_len = usize::from(ctrl) + 1;
                    if pos + 2 > payload.len() {
                        return Err("truncated RLE run pixel".to_string());
                    }
                    if written + run_len > expected_pixels {
                        return Err("RLE run overflows target rect".to_string());
                    }
                    let color = unpack_rgb565(u16::from_le_bytes([payload[pos], payload[pos + 1]]));
                    pos += 2;
                    for _ in 0..run_len {
                        let dst = (ry + written / rw) * frame_w + (rx + written % rw);
                        target_argb[dst] = color;
                        written += 1;
                    }
                } else {
                    let lit_len = usize::from(ctrl & 0x7F) + 1;
                    let byte_len = lit_len * 2;
                    if pos + byte_len > payload.len() {
                        return Err("truncated RLE literal pixels".to_string());
                    }
                    if written + lit_len > expected_pixels {
                        return Err("RLE literal overflows target rect".to_string());
                    }
                    for pair in payload[pos..pos + byte_len].chunks_exact(2) {
                        let dst = (ry + written / rw) * frame_w + (rx + written % rw);
                        target_argb[dst] = unpack_rgb565(u16::from_le_bytes([pair[0], pair[1]]));
                        written += 1;
                    }
                    pos += byte_len;
                }
            }

            if written != expected_pixels {
                return Err(format!(
                    "incomplete RLE stream: decoded {written} pixels, expected {expected_pixels}"
                ));
            }
        }
    }

    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb565_pack_and_unpack_round_trip_primaries() {
        assert_eq!(pack_rgb565(0, 0, 0), 0x0000);
        assert_eq!(pack_rgb565(255, 255, 255), 0xFFFF);
        assert_eq!(pack_rgb565(255, 0, 0), 0xF800);
        assert_eq!(pack_rgb565(0, 255, 0), 0x07E0);
        assert_eq!(pack_rgb565(0, 0, 255), 0x001F);

        assert_eq!(unpack_rgb565(0x0000), 0x0000_0000);
        assert_eq!(unpack_rgb565(0xFFFF), 0x00FF_FFFF);
        assert_eq!(unpack_rgb565(0xF800), 0x00FF_0000);
        assert_eq!(unpack_rgb565(0x07E0), 0x0000_FF00);
        assert_eq!(unpack_rgb565(0x001F), 0x0000_00FF);
    }

    #[test]
    fn rle_and_dirty_rect_patch_round_trip() {
        let w = 20u16;
        let h = 10u16;
        let bg = pack_rgb565(0x14, 0x14, 0x15);
        let accent = pack_rgb565(0xE5, 0xA0, 0x3D);

        let prev = vec![bg; usize::from(w) * usize::from(h)];
        assert_eq!(diff_dirty_rect(&prev, &prev, w, h), None);

        let mut next = prev.clone();
        // Mutate a 4x3 region at (5, 2)
        for y in 2..5 {
            for x in 5..9 {
                next[y * usize::from(w) + x] = if (x + y) % 2 == 0 { accent } else { 0xFFFF };
            }
        }

        let rect = diff_dirty_rect(&prev, &next, w, h).expect("expected dirty rect");
        assert_eq!(rect, Rect { x: 5, y: 2, w: 4, h: 3 });

        // Encode initial full frame (solid bg compresses heavily via RLE)
        let (full_pkt, enc) = encode_frame_packet(
            FrameKind::Full,
            Rect { x: 0, y: 0, w, h },
            1,
            &prev,
        );
        assert_eq!(enc, PixelEncoding::RleRgb565);
        assert!(full_pkt.len() < 30);

        let mut fb = vec![0u32; usize::from(w) * usize::from(h)];
        let hdr = decode_frame_packet_into(&full_pkt, &mut fb, usize::from(w), usize::from(h))
            .expect("full decode failed");
        assert_eq!(hdr.kind, FrameKind::Full);
        assert_eq!(hdr.seq, 1);

        // Apply dirty-rect patch
        let patch_pixels = extract_rect(&next, w, rect);
        let (patch_pkt, _) = encode_frame_packet(FrameKind::Patch, rect, 2, &patch_pixels);
        let hdr2 = decode_frame_packet_into(&patch_pkt, &mut fb, usize::from(w), usize::from(h))
            .expect("patch decode failed");
        assert_eq!(hdr2.kind, FrameKind::Patch);
        assert_eq!(hdr2.rect, rect);
        assert_eq!(hdr2.seq, 2);

        // Every pixel in fb must now match `next` unpacked
        for (idx, &expected_565) in next.iter().enumerate() {
            assert_eq!(fb[idx], unpack_rgb565(expected_565));
        }
    }

    #[test]
    fn rle_handles_long_runs_over_128_and_mixed_literals() {
        let mut pixels = vec![0x1234u16; 300];
        pixels.extend_from_slice(&[1, 2, 3, 4, 5, 5, 5, 6, 7]);
        let rle = encode_rle_rgb565(&pixels);
        let header = FrameHeader {
            kind: FrameKind::Full,
            encoding: PixelEncoding::RleRgb565,
            rect: Rect {
                x: 0,
                y: 0,
                w: pixels.len() as u16,
                h: 1,
            },
            seq: 7,
        };
        let mut pkt = Vec::from(header.encode());
        pkt.extend_from_slice(&rle);

        let mut fb = vec![0u32; pixels.len()];
        decode_frame_packet_into(&pkt, &mut fb, pixels.len(), 1).expect("decode failed");
        for (i, &px) in pixels.iter().enumerate() {
            assert_eq!(fb[i], unpack_rgb565(px));
        }
    }

    #[test]
    fn control_messages_serialize_and_slider_maps_positions() {
        let msg = ClientMessage::Slider {
            id: "light.desk".to_string(),
            value: 64,
            is_final: true,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"slider\""));
        assert!(json.contains("\"final\":true"));
        let decoded: ClientMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, msg);

        let rect = Rect {
            x: 100,
            y: 200,
            w: 201,
            h: 24,
        };
        assert_eq!(slider_value_for_pos(rect, 0, 100, true, 100, 210), 0);
        assert_eq!(slider_value_for_pos(rect, 0, 100, true, 200, 210), 50);
        assert_eq!(slider_value_for_pos(rect, 0, 100, true, 300, 210), 100);
    }
}

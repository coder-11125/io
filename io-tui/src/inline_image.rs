//! Images in the terminal: a tool's image result (a `read` of a PNG, a
//! `screenshot`) drawn inline where the terminal supports it.
//!
//! - Kitty graphics protocol (kitty, Ghostty, and WezTerm's kitty mode
//!   via `TERM=xterm-kitty`): PNG only, sent in 4096-byte chunks.
//! - iTerm2's OSC 1337 inline files (iTerm2, WezTerm): any format.
//!
//! Elsewhere (and inside tmux / screen, which swallow these sequences)
//! nothing is drawn and the caller shows a one-line placeholder instead.
//! `IO_INLINE_IMAGES=0` turns drawing off; `=kitty` or `=iterm` forces a
//! protocol.

use base64::Engine;
use std::io::Write;

/// Images are never drawn wider than this many cells.
pub const MAX_COLUMNS: u32 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Kitty,
    Iterm,
    None,
}

/// The protocol the terminal speaks, judged from its environment
/// (`get` looks a variable up).
pub fn detect_with(get: impl Fn(&str) -> Option<String>) -> Protocol {
    match get("IO_INLINE_IMAGES")
        .as_deref()
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("0" | "off" | "false" | "no") => return Protocol::None,
        Some("kitty") => return Protocol::Kitty,
        Some("iterm" | "iterm2") => return Protocol::Iterm,
        _ => {}
    }
    // Multiplexers drop (or mangle) graphics escapes.
    if get("TMUX").is_some() || get("STY").is_some() {
        return Protocol::None;
    }
    let term = get("TERM").unwrap_or_default();
    let program = get("TERM_PROGRAM").unwrap_or_default();
    if get("KITTY_WINDOW_ID").is_some()
        || term == "xterm-kitty"
        || term == "xterm-ghostty"
        || program == "ghostty"
    {
        return Protocol::Kitty;
    }
    if program == "iTerm.app" || program == "WezTerm" || get("ITERM_SESSION_ID").is_some() {
        return Protocol::Iterm;
    }
    Protocol::None
}

pub fn detect() -> Protocol {
    detect_with(|k| std::env::var(k).ok())
}

/// Width and height in pixels, read from the image header (PNG, JPEG, GIF,
/// WebP).
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let be32 = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let le16 = |b: &[u8]| u16::from_le_bytes([b[0], b[1]]) as u32;
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some((be32(&bytes[16..20]), be32(&bytes[20..24])));
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some((le16(&bytes[6..8]), le16(&bytes[8..10])));
    }
    if bytes.len() >= 30 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return match &bytes[12..16] {
            b"VP8X" => {
                let w = 1 + (bytes[24] as u32 | (bytes[25] as u32) << 8 | (bytes[26] as u32) << 16);
                let h = 1 + (bytes[27] as u32 | (bytes[28] as u32) << 8 | (bytes[29] as u32) << 16);
                Some((w, h))
            }
            b"VP8 " => Some((le16(&bytes[26..28]) & 0x3fff, le16(&bytes[28..30]) & 0x3fff)),
            b"VP8L" => {
                let b = &bytes[21..25];
                let w = 1 + (((b[1] as u32 & 0x3f) << 8) | b[0] as u32);
                let h = 1
                    + (((b[3] as u32 & 0xf) << 10)
                        | ((b[2] as u32) << 2)
                        | ((b[1] as u32 & 0xc0) >> 6));
                Some((w, h))
            }
            _ => None,
        };
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        // Walk the JPEG segments to a start-of-frame marker.
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xff {
                return None;
            }
            let marker = bytes[i + 1];
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

/// How many cells wide to draw an image `px` pixels wide: about 10 pixels a
/// cell, at most [`MAX_COLUMNS`] and the terminal width less a margin.
pub fn columns_for(px: u32, term_cols: u16) -> u32 {
    let fit = (term_cols as u32).saturating_sub(6).max(10);
    px.div_ceil(10).clamp(1, MAX_COLUMNS.min(fit))
}

/// The escape sequence that draws the image, if `protocol` can show
/// `media_type`.
pub fn sequence(
    protocol: Protocol,
    media_type: &str,
    base64_data: &str,
    columns: u32,
) -> Option<String> {
    match protocol {
        Protocol::None => None,
        // Kitty's PNG format is the only compressed one it decodes.
        Protocol::Kitty if media_type != "image/png" => None,
        Protocol::Kitty => {
            let chunks: Vec<&[u8]> = base64_data.as_bytes().chunks(4096).collect();
            let mut out = String::with_capacity(base64_data.len() + chunks.len() * 32);
            for (i, chunk) in chunks.iter().enumerate() {
                let more = u8::from(i + 1 < chunks.len());
                let chunk = std::str::from_utf8(chunk).unwrap_or_default();
                if i == 0 {
                    out.push_str(&format!(
                        "\x1b_Gf=100,a=T,q=2,c={columns},m={more};{chunk}\x1b\\"
                    ));
                } else {
                    out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
                }
            }
            Some(out)
        }
        Protocol::Iterm => {
            let size = base64_data.len() / 4 * 3;
            Some(format!(
                "\x1b]1337;File=inline=1;size={size};width={columns};preserveAspectRatio=1:{base64_data}\x07"
            ))
        }
    }
}

/// `[image png 800×600]`.
pub fn placeholder(media_type: &str, dims: Option<(u32, u32)>) -> String {
    let kind = media_type.strip_prefix("image/").unwrap_or(media_type);
    match dims {
        Some((w, h)) => format!("[image {kind} {w}×{h}]"),
        None => format!("[image {kind}]"),
    }
}

/// Draw the image at the cursor, on a line of its own, when the terminal
/// can; returns the placeholder text to keep in the scrollback either way.
pub fn show(media_type: &str, base64_data: &str) -> String {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(base64_data)
        .unwrap_or_default();
    let dims = dimensions(&bytes);
    let label = placeholder(media_type, dims);
    let term_cols = crossterm::terminal::size().map(|(w, _)| w).unwrap_or(80);
    let columns = columns_for(dims.map_or(400, |(w, _)| w), term_cols);
    match sequence(detect(), media_type, base64_data, columns) {
        Some(seq) => {
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "\r\n    {seq}\r\n");
            let _ = out.flush();
        }
        None => {
            print!("\r\n    \x1b[2m{label}\x1b[0m\r\n");
            let _ = std::io::stdout().flush();
        }
    }
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn protocols_follow_the_terminal() {
        assert_eq!(
            detect_with(env(&[("KITTY_WINDOW_ID", "1")])),
            Protocol::Kitty
        );
        assert_eq!(
            detect_with(env(&[("TERM", "xterm-ghostty")])),
            Protocol::Kitty
        );
        assert_eq!(
            detect_with(env(&[("TERM_PROGRAM", "iTerm.app")])),
            Protocol::Iterm
        );
        assert_eq!(
            detect_with(env(&[("TERM_PROGRAM", "WezTerm")])),
            Protocol::Iterm
        );
        assert_eq!(
            detect_with(env(&[("TERM_PROGRAM", "Apple_Terminal")])),
            Protocol::None
        );
        assert_eq!(
            detect_with(env(&[("TERM_PROGRAM", "iTerm.app"), ("TMUX", "/tmp/x")])),
            Protocol::None
        );
        assert_eq!(
            detect_with(env(&[("KITTY_WINDOW_ID", "1"), ("IO_INLINE_IMAGES", "0")])),
            Protocol::None
        );
        assert_eq!(
            detect_with(env(&[("IO_INLINE_IMAGES", "iterm")])),
            Protocol::Iterm
        );
    }

    #[test]
    fn dimensions_come_from_the_header() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&800u32.to_be_bytes());
        png.extend_from_slice(&600u32.to_be_bytes());
        assert_eq!(dimensions(&png), Some((800, 600)));
        let gif = b"GIF89a\x40\x01\xf0\x00".to_vec();
        assert_eq!(dimensions(&gif), Some((320, 240)));
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0, 100, 0, 200, 3, 0, 0,
        ];
        assert_eq!(dimensions(&jpeg), Some((200, 100)));
        assert_eq!(dimensions(b"nope"), None);
    }

    #[test]
    fn sequences_per_protocol() {
        let data = "A".repeat(5000);
        let kitty = sequence(Protocol::Kitty, "image/png", &data, 40).unwrap();
        assert!(kitty.starts_with("\x1b_Gf=100,a=T,q=2,c=40,m=1;"));
        assert!(kitty.contains("\x1b_Gm=0;"));
        assert_eq!(kitty.matches("\x1b_G").count(), 2);
        assert_eq!(sequence(Protocol::Kitty, "image/jpeg", &data, 40), None);
        let iterm = sequence(Protocol::Iterm, "image/jpeg", "QUJD", 20).unwrap();
        assert_eq!(
            iterm,
            "\x1b]1337;File=inline=1;size=3;width=20;preserveAspectRatio=1:QUJD\x07"
        );
        assert_eq!(sequence(Protocol::None, "image/png", "QUJD", 20), None);
    }

    #[test]
    fn widths_and_placeholders() {
        assert_eq!(columns_for(300, 200), 30);
        assert_eq!(columns_for(4000, 200), MAX_COLUMNS);
        assert_eq!(columns_for(4000, 40), 34);
        assert_eq!(
            placeholder("image/png", Some((800, 600))),
            "[image png 800×600]"
        );
        assert_eq!(placeholder("image/webp", None), "[image webp]");
    }
}

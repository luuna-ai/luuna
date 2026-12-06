//! "Copy this screen": the focused pane's plain text goes to the clipboard. Delivery is an
//! OSC 52 sequence written to our own terminal (it reaches the local clipboard through tmux
//! with `set-clipboard on` and over SSH), plus `pbcopy` on macOS or `wl-copy`/`xclip` on
//! Linux when present. Only outgoing text is encoded here; incoming runtime text keeps being
//! stripped of OSC sequences by `protocol::safe_text`.
use ratatui::{buffer::Buffer, layout::Rect};
use std::io::Write;

/// Box-drawing and block characters a pane frame is drawn with.
fn is_frame(c: char) -> bool {
    matches!(c, '\u{2500}'..='\u{259f}')
}

/// The plain text a rectangle of the drawn buffer shows: one line per row, trailing spaces
/// trimmed, the pane's frame (border characters at the row's edges and rows that are only
/// frame) dropped while a title on the frame stays as its own row, and leading and trailing blank rows removed. Styles never appear.
pub fn buffer_text(buffer: &Buffer, area: Rect) -> String {
    let area = area.intersection(buffer.area);
    let mut rows = Vec::new();
    for y in area.top()..area.bottom() {
        let mut row = String::new();
        let mut skip = 0;
        for x in area.left()..area.right() {
            // A wide character covers the cells after it; they are not text of their own.
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let symbol = buffer[(x, y)].symbol();
            skip = unicode_width::UnicodeWidthStr::width(symbol).saturating_sub(1);
            row.push_str(symbol);
        }
        let row = row.trim_end();
        let row = row
            .strip_prefix(|c: char| is_frame(c))
            .unwrap_or(row)
            .trim_end_matches(|c: char| is_frame(c) || c == ' ');
        if row.chars().all(|c| is_frame(c) || c == ' ') && !row.is_empty() {
            continue;
        }
        rows.push(row.to_string());
    }
    while rows.last().is_some_and(|r| r.is_empty()) {
        rows.pop();
    }
    let start = rows
        .iter()
        .position(|r| !r.is_empty())
        .unwrap_or(rows.len());
    rows[start..].join("\n")
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64.
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The OSC 52 sequence that sets the system clipboard to `text`, terminated with ST.
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x1b\\", base64(text.as_bytes()))
}

/// Hands `text` to the clipboard: OSC 52 through `out`, then the platform's clipboard tool
/// when one is installed. Returns whether a local tool accepted it.
pub fn deliver<W: Write>(out: &mut W, text: &str) -> bool {
    let _ = out.write_all(osc52(text).as_bytes());
    let _ = out.flush();
    let tools: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(target_os = "linux") {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
        } else {
            &[("xclip", &["-selection", "clipboard"])]
        }
    } else {
        &[]
    };
    for (program, args) in tools {
        if pipe(program, args, text) {
            return true;
        }
    }
    false
}

fn pipe(program: &str, args: &[&str], text: &str) -> bool {
    use std::process::{Command, Stdio};
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .is_some_and(|mut stdin| stdin.write_all(text.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
}

/// The status line after a copy.
pub fn status(text: &str) -> String {
    let lines = if text.is_empty() {
        0
    } else {
        text.lines().count()
    };
    format!("Copied {lines} line{}", if lines == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::widgets::{Block, Borders, Paragraph, Widget};

    #[test]
    fn base64_matches_rfc_4648_vectors() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), expected);
        }
    }

    #[test]
    fn osc52_wraps_base64_in_the_clipboard_sequence() {
        assert_eq!(osc52("hi\n"), "\x1b]52;c;aGkK\x1b\\");
        // The payload never carries a raw escape, whatever the text holds.
        assert_eq!(osc52("\x1b").matches('\x1b').count(), 2);
    }

    #[test]
    fn buffer_text_drops_frame_styles_and_trailing_space() {
        let area = Rect::new(0, 0, 20, 5);
        let mut buffer = Buffer::empty(area);
        Paragraph::new("alpha  \n  beta wide 世界")
            .block(Block::default().borders(Borders::ALL).title(" Pane "))
            .render(area, &mut buffer);
        assert_eq!(buffer_text(&buffer, area), " Pane\nalpha\n  beta wide 世界");
    }

    #[test]
    fn buffer_text_keeps_unframed_rows() {
        let area = Rect::new(0, 0, 10, 3);
        let mut buffer = Buffer::empty(area);
        Paragraph::new("one\n\nthree").render(area, &mut buffer);
        assert_eq!(buffer_text(&buffer, area), "one\n\nthree");
        assert_eq!(status("one\n\nthree"), "Copied 3 lines");
        assert_eq!(status("x"), "Copied 1 line");
    }
}

//! Colours and small style helpers shared by every screen.

use gpui::{Div, div, prelude::*, px, rgb};

pub const BG: u32 = 0x121316;
pub const SIDEBAR: u32 = 0x0d0e10;
pub const SURFACE: u32 = 0x181a1e;
pub const SURFACE_HI: u32 = 0x212328;
pub const FIELD: u32 = 0x0e0f12;
pub const BORDER: u32 = 0x272a30;
pub const BORDER_HI: u32 = 0x383c44;
pub const TEXT: u32 = 0xe6e7ea;
pub const DIM: u32 = 0x9a9fa9;
pub const FAINT: u32 = 0x6b707a;
pub const ACCENT: u32 = 0x4a90d9;
pub const ACCENT_DIM: u32 = 0x1d2a3a;
pub const GOOD: u32 = 0x4fae80;
pub const GOOD_DIM: u32 = 0x1b2a24;
pub const BAD: u32 = 0xe0564e;
pub const BAD_DIM: u32 = 0x2d1e1f;
pub const WARN: u32 = 0xd4a23c;
pub const WARN_DIM: u32 = 0x2c2619;

pub const MONO: &str = "Cascadia Mono";

/// Latency in milliseconds with sensible precision.
pub fn ms_us(us: u64) -> String {
    ms(us as f64 / 1000.0)
}

pub fn ms(v: f64) -> String {
    if v >= 1000.0 {
        format!("{:.2} s", v / 1000.0)
    } else if v >= 100.0 {
        format!("{v:.0} ms")
    } else if v >= 10.0 {
        format!("{v:.1} ms")
    } else {
        format!("{v:.2} ms")
    }
}

pub fn count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out.chars().rev().collect()
}

pub fn duration(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

pub fn row() -> Div {
    div().flex().items_center()
}

pub fn col() -> Div {
    div().flex().flex_col()
}

/// Small uppercase caption.
pub fn caption(text: &str) -> Div {
    div().text_size(px(11.)).text_color(rgb(FAINT)).child(text.to_uppercase())
}

/// Local date and time for a Unix timestamp in milliseconds.
pub fn when(unix_ms: u64) -> String {
    use time::{OffsetDateTime, UtcOffset, macros::format_description};
    let Ok(t) = OffsetDateTime::from_unix_timestamp_nanos(unix_ms as i128 * 1_000_000) else {
        return String::new();
    };
    let t = t.to_offset(UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC));
    t.format(format_description!("[year]-[month]-[day] [hour]:[minute]")).unwrap_or_default()
}

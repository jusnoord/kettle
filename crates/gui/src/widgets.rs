//! Design system: palette, theme and shared widget styles.
//!
//! Deep slate surfaces with a warm copper accent; green is reserved for Play.

use iced::widget::{button, container, image, text, text_input};

use iced::{Background, Border, Color, Element, Shadow, Theme, Vector};
use kettle_core::backends::Phase;
use kettle_core::steam::auth::QrCode;
use kettle_core::steam::protondb::Tier;

use crate::{ActiveJob, Badge, Message};

pub const BG: Color = Color::from_rgb8(0x0e, 0x11, 0x17);
pub const SURFACE: Color = Color::from_rgb8(0x15, 0x19, 0x21);
pub const RAISED: Color = Color::from_rgb8(0x1d, 0x23, 0x2d);
pub const BORDER: Color = Color::from_rgb8(0x2a, 0x31, 0x3d);
pub const TEXT: Color = Color::from_rgb8(0xe6, 0xe9, 0xef);
pub const MUTED: Color = Color::from_rgb8(0x8d, 0x96, 0xa5);
pub const FAINT: Color = Color::from_rgb8(0x5c, 0x65, 0x73);
pub const ACCENT: Color = Color::from_rgb8(0xf0, 0x94, 0x5a);
pub const PLAY: Color = Color::from_rgb8(0x2f, 0xb8, 0x6c);
pub const STOP: Color = Color::from_rgb8(0xc9, 0x4a, 0x44);
pub const BUSY: Color = Color::from_rgb8(0x3b, 0x6f, 0xb0);
pub const WARNING: Color = Color::from_rgb8(0xe0, 0xb0, 0x50);
pub const OK: Color = Color::from_rgb8(0x7c, 0xc7, 0x8a);
pub const ERROR: Color = Color::from_rgb8(0xff, 0x6b, 0x6b);
pub const NOTICE_BG: Color = Color::from_rgb8(0x2e, 0x25, 0x1a);
const GREY: Color = Color::from_rgb8(0x3a, 0x41, 0x4d);

pub fn alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

pub fn theme() -> Theme {
    Theme::custom(
        "kettle",
        iced::theme::Palette { background: BG, text: TEXT, primary: ACCENT, success: PLAY, warning: WARNING, danger: STOP },
    )
}

pub fn surface(_: &Theme) -> container::Style {
    container::Style { background: Some(Background::Color(SURFACE)), ..Default::default() }
}

/// Bordered, rounded box for grouped content.
pub fn boxed(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(RAISED)),
        border: Border { color: BORDER, width: 1.0, radius: 10.0.into() },
        ..Default::default()
    }
}

/// Filled button in `color` (Play, Stop, primary actions).
pub fn solid(color: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let c = match status {
            button::Status::Hovered => Color { r: (color.r * 1.12).min(1.0), g: (color.g * 1.12).min(1.0), b: (color.b * 1.12).min(1.0), a: 1.0 },
            button::Status::Pressed => Color { r: color.r * 0.9, g: color.g * 0.9, b: color.b * 0.9, a: 1.0 },
            button::Status::Disabled => alpha(color, 0.45),
            button::Status::Active => color,
        };
        button::Style {
            background: Some(Background::Color(c)),
            text_color: if matches!(status, button::Status::Disabled) { alpha(Color::WHITE, 0.6) } else { Color::WHITE },
            border: Border::default().rounded(8),
            shadow: Shadow { color: alpha(Color::BLACK, 0.3), offset: Vector::new(0.0, 2.0), blur_radius: 6.0 },
            ..Default::default()
        }
    }
}

/// Quiet bordered button for secondary actions.
pub fn ghost(_: &Theme, status: button::Status) -> button::Style {
    let (bg, border) = match status {
        button::Status::Hovered => (RAISED, Color::from_rgb8(0x3a, 0x43, 0x52)),
        button::Status::Pressed => (BORDER, BORDER),
        _ => (Color::TRANSPARENT, BORDER),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: if matches!(status, button::Status::Disabled) { FAINT } else { TEXT },
        border: Border { color: border, width: 1.0, radius: 8.0.into() },
        ..Default::default()
    }
}

/// Ghost button that turns red on hover (Uninstall, Reset).
pub fn ghost_danger(theme: &Theme, status: button::Status) -> button::Style {
    let mut s = ghost(theme, status);
    s.text_color = if matches!(status, button::Status::Hovered) { ERROR } else { alpha(ERROR, 0.85) };
    s
}

/// Borderless text button (links, list items).
pub fn link(_: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: matches!(status, button::Status::Hovered).then_some(Background::Color(RAISED)),
        text_color: if matches!(status, button::Status::Hovered) { TEXT } else { MUTED },
        border: Border::default().rounded(6),
        ..Default::default()
    }
}

/// Segmented-control / nav chip. `active` draws the accent.
pub fn chip(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered);
        button::Style {
            background: Some(Background::Color(if active {
                alpha(ACCENT, 0.16)
            } else if hovered {
                RAISED
            } else {
                Color::TRANSPARENT
            })),
            text_color: if active { ACCENT } else if hovered { TEXT } else { MUTED },
            border: Border::default().rounded(999),
            ..Default::default()
        }
    }
}

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let focused = matches!(status, text_input::Status::Focused { .. });
    text_input::Style {
        background: Background::Color(if focused { RAISED } else { Color::from_rgb8(0x18, 0x1d, 0x26) }),
        border: Border { color: if focused { alpha(ACCENT, 0.7) } else { BORDER }, width: 1.0, radius: 8.0.into() },
        icon: MUTED,
        placeholder: FAINT,
        value: TEXT,
        selection: alpha(ACCENT, 0.35),
    }
}

pub fn progress(_: &Theme) -> iced::widget::progress_bar::Style {
    iced::widget::progress_bar::Style {
        background: Background::Color(BORDER),
        bar: Background::Color(ACCENT),
        border: Border::default().rounded(999),
    }
}

/// Small caps-style section label.
pub fn label<'a>(t: &'a str) -> iced::widget::Text<'a> {
    text(t).size(11).color(FAINT)
}

/// ProtonDB's own tier colours.
pub fn tier_colors(tier: Tier) -> (Color, Color) {
    let dark = Color::from_rgb8(0x11, 0x11, 0x11);
    match tier {
        Tier::Platinum => (Color::from_rgb8(0xb4, 0xc7, 0xdc), dark),
        Tier::Gold => (Color::from_rgb8(0xcf, 0xb5, 0x3b), dark),
        Tier::Silver => (Color::from_rgb8(0xa6, 0xa6, 0xa6), dark),
        Tier::Bronze => (Color::from_rgb8(0xcd, 0x7f, 0x32), dark),
        Tier::Borked => (Color::from_rgb8(0xff, 0x00, 0x00), Color::WHITE),
        Tier::Native => (Color::from_rgb8(0x2e, 0x7d, 0x32), Color::WHITE),
        Tier::Pending | Tier::Unknown => (GREY, Color::WHITE),
    }
}

pub fn pill<'a>(label: impl text::IntoFragment<'a>, bg: Color, fg: Color) -> Element<'a, Message> {
    container(text(label).size(11).color(fg).line_height(1.4))
        .padding([2, 8])
        .style(move |_| container::Style {
            background: Some(Background::Color(bg)),
            border: Border::default().rounded(10),
            ..Default::default()
        })
        .into()
}

pub fn linux_pill<'a>() -> Element<'a, Message> {
    pill("Linux native", Color::from_rgb8(0x2e, 0x7d, 0x32), Color::WHITE)
}

/// Neutral outlined tag.
pub fn tag<'a>(label: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    container(text(label).size(11).color(MUTED).line_height(1.4))
        .padding([2, 8])
        .style(|_| container::Style {
            border: Border { color: BORDER, width: 1.0, radius: 10.0.into() },
            ..Default::default()
        })
        .into()
}

/// ProtonDB badge. `detailed` adds confidence and report count.
pub fn badge<'a>(badge: Option<&Badge>, detailed: bool) -> Element<'a, Message> {
    match badge {
        None | Some(Badge::Loading) => pill("ProtonDB …", GREY, Color::WHITE),
        Some(Badge::Failed) => pill("ProtonDB ?", GREY, Color::WHITE),
        Some(Badge::NoReports) => pill("No reports", GREY, Color::WHITE),
        Some(Badge::Found(s)) => {
            let label = if !detailed {
                s.tier.to_string()
            } else if s.confidence.is_empty() {
                format!("{} · {} reports", s.tier, s.total)
            } else {
                format!("{} · {} · {} reports", s.tier, s.confidence, s.total)
            };
            let (bg, fg) = tier_colors(s.tier);
            pill(label, bg, fg)
        }
    }
}

/// One-line description and overall fraction of a running job.
pub fn job_status(active: &ActiveJob) -> (String, Option<f32>) {
    let verb = match active.job.kind {
        kettle_core::backends::JobKind::Install => "Installing",
        kettle_core::backends::JobKind::Update => "Updating",
        kettle_core::backends::JobKind::Verify => "Verifying",
    };
    let Some(p) = &active.progress else {
        return (format!("{verb} – starting…"), None);
    };
    let label = match (p.phase, p.fraction) {
        (Phase::Connecting, _) => format!("{verb} – connecting to Steam…"),
        (Phase::Preparing, _) => format!("{verb} – reading manifests…"),
        (Phase::Validating, Some(f)) => format!("Checking files {:.0}%", f * 100.0),
        (Phase::Downloading, Some(f)) => format!("{verb} {:.0}%", f * 100.0),
        (_, None) => format!("{verb}…"),
    };
    let label = match (active.download_bytes, p.fraction, p.phase) {
        (Some(total), Some(f), Phase::Downloading) => {
            format!("{label} · {} / {}", fmt_bytes((total as f64 * f64::from(f)) as u64), fmt_bytes(total))
        }
        _ => label,
    };
    (label, p.fraction)
}

/// Render a QR code as a crisp image: `scale` pixels per module.
pub fn qr_handle(code: &QrCode, scale: usize) -> image::Handle {
    let side = code.size * scale;
    let mut pixels = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            let v = if code.get(x / scale, y / scale) { 0 } else { 255 };
            pixels.extend_from_slice(&[v, v, v, 255]);
        }
    }
    image::Handle::from_rgba(side as u32, side as u32, pixels)
}

pub fn fmt_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 { format!("{b} B") } else { format!("{v:.1} {}", UNITS[unit]) }
}

/// "12.5 h", "40 min".
pub fn fmt_hours(minutes: u64) -> String {
    if minutes < 60 { format!("{minutes} min") } else { format!("{:.1} h", minutes as f64 / 60.0) }
}

#[cfg(test)]
mod tests {
    use super::fmt_bytes;

    #[test]
    fn bytes() {
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(8_896_704), "8.9 MB");
        assert_eq!(fmt_bytes(138_138_080), "138.1 MB");
        assert_eq!(fmt_bytes(12_000_000_000), "12.0 GB");
    }
}

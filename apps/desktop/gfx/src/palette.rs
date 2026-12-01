//! Design tokens: colours, spacing, radii, type sizes.
//!
//! Colours are Tailwind CSS's ramps (MIT licensed), from 50 (lightest) to
//! 950 (darkest), index 0 to 10. The look, after Skift OS: near-black zinc
//! surfaces, hairline zinc-800 borders, one blue accent, soft shadows only
//! under floating things.

use crate::Color;

/// A colour ramp: 50, 100, 200, ... 900, 950.
pub type Ramp = [Color; 11];

const fn ramp(hex: [u32; 11]) -> Ramp {
    let mut out = [Color::BLACK; 11];
    let mut i = 0;
    while i < 11 {
        out[i] = Color::rgb(hex[i]);
        i += 1;
    }
    out
}

pub const ZINC: Ramp = ramp([
    0xfafafa, 0xf4f4f5, 0xe4e4e7, 0xd4d4d8, 0xa1a1aa, 0x71717a, 0x52525b, 0x3f3f46, 0x27272a,
    0x18181b, 0x09090b,
]);
pub const BLUE: Ramp = ramp([
    0xeff6ff, 0xdbeafe, 0xbfdbfe, 0x93c5fd, 0x60a5fa, 0x3b82f6, 0x2563eb, 0x1d4ed8, 0x1e40af,
    0x1e3a8a, 0x172554,
]);
pub const RED: Ramp = ramp([
    0xfef2f2, 0xfee2e2, 0xfecaca, 0xfca5a5, 0xf87171, 0xef4444, 0xdc2626, 0xb91c1c, 0x991b1b,
    0x7f1d1d, 0x450a0a,
]);
pub const GREEN: Ramp = ramp([
    0xf0fdf4, 0xdcfce7, 0xbbf7d0, 0x86efac, 0x4ade80, 0x22c55e, 0x16a34a, 0x15803d, 0x166534,
    0x14532d, 0x052e16,
]);
pub const AMBER: Ramp = ramp([
    0xfffbeb, 0xfef3c7, 0xfde68a, 0xfcd34d, 0xfbbf24, 0xf59e0b, 0xd97706, 0xb45309, 0x92400e,
    0x78350f, 0x451a03,
]);
pub const VIOLET: Ramp = ramp([
    0xf5f3ff, 0xede9fe, 0xddd6fe, 0xc4b5fd, 0xa78bfa, 0x8b5cf6, 0x7c3aed, 0x6d28d9, 0x5b21b6,
    0x4c1d95, 0x2e1065,
]);

/// Index into a ramp by its Tailwind name.
pub const fn shade(step: u16) -> usize {
    match step {
        50 => 0,
        950 => 10,
        _ => (step / 100) as usize,
    }
}

// Roles.
/// The desktop and window backgrounds.
pub const BACKGROUND: Color = ZINC[10];
/// Raised surfaces: panels, cards, the top bar's buttons.
pub const SURFACE: Color = ZINC[9];
pub const SURFACE_HOVER: Color = ZINC[8];
pub const BORDER: Color = ZINC[8];
pub const TEXT: Color = ZINC[0];
pub const TEXT_MUTED: Color = ZINC[4];
pub const ACCENT: Color = BLUE[5];
pub const ACCENT_HOVER: Color = BLUE[4];
pub const DANGER: Color = RED[5];

// Spacing: Tailwind's scale, 1 unit = 4 px.
pub const SPACE_1: f64 = 4.0;
pub const SPACE_2: f64 = 8.0;
pub const SPACE_3: f64 = 12.0;
pub const SPACE_4: f64 = 16.0;
pub const SPACE_6: f64 = 24.0;
pub const SPACE_8: f64 = 32.0;

// Corner radii.
pub const RADIUS_SMALL: f64 = 6.0;
pub const RADIUS_WINDOW: f64 = 8.0;
pub const RADIUS_PANEL: f64 = 12.0;
pub const RADIUS_PILL: f64 = 999.0;

// Type sizes: Material 3's scale.
pub const LABEL: f32 = 12.0;
pub const BODY: f32 = 14.0;
pub const TITLE: f32 = 16.0;
pub const HEADLINE: f32 = 24.0;
pub const DISPLAY: f32 = 36.0;

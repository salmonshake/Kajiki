//! Design tokens (colors and dimensions) for the GPUI candidate UI.

use gpui::{Hsla, WindowAppearance, rgb};

pub const PANEL_PADDING: f32 = 4.0;
pub const ROW_HEIGHT: f32 = 28.0;
pub const ROW_PADDING_X: f32 = 8.0;
pub const ROW_PADDING_Y: f32 = 4.0;

pub const RADIUS_SM: f32 = 4.0;
pub const RADIUS_MD: f32 = 6.0;
pub const RADIUS_LG: f32 = 10.0;
pub const RADIUS_XL: f32 = 12.0;

pub const INDEX_WIDTH: f32 = 18.0;
pub const INDEX_GAP: f32 = 6.0;
pub const ANNOTATION_GAP: f32 = 12.0;
pub const ANNOTATION_MAX_WIDTH: f32 = 96.0;

pub const FOOTER_HEIGHT: f32 = 26.0;
pub const PREDICTION_HEADER_HEIGHT: f32 = 22.0;

pub const PANEL_MIN_WIDTH: f32 = 220.0;
pub const PANEL_MAX_WIDTH: f32 = 420.0;
pub const PREDICTION_MIN_WIDTH: f32 = 200.0;
pub const PREDICTION_MAX_WIDTH: f32 = 360.0;
pub const HUD_SIZE: f32 = 48.0;

pub const FONT_SIZE_XS: f32 = 11.0;
pub const FONT_SIZE_SM: f32 = 12.0;
pub const FONT_SIZE_MD: f32 = 14.0;
pub const FONT_SIZE_HUD: f32 = 22.0;
pub const LINE_HEIGHT_ROW: f32 = 20.0;
pub const LINE_HEIGHT_SM: f32 = 16.0;

/// Color palette resolved for a light or dark window appearance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub bg: Hsla,
    pub surface: Hsla,
    pub surface_subtle: Hsla,
    pub surface_hover: Hsla,
    pub text: Hsla,
    pub text_muted: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub border: Hsla,
    pub divider: Hsla,
    pub focus: Hsla,
}

impl Theme {
    /// Returns the light-mode color tokens from `tokens.json`.
    pub fn light() -> Self {
        Self {
            bg: rgb(0xf5f5f7).into(),
            surface: rgb(0xffffff).into(),
            surface_subtle: rgb(0xf0f0f5).into(),
            surface_hover: rgb(0xe8e8ee).into(),
            text: rgb(0x1d1d1f).into(),
            text_muted: rgb(0x5e5e66).into(),
            primary: rgb(0x005fcc).into(),
            on_primary: rgb(0xffffff).into(),
            border: rgb(0x8a8a93).into(),
            divider: rgb(0xdcdce2).into(),
            focus: rgb(0x005fcc).into(),
        }
    }

    /// Returns the dark-mode color tokens from `tokens.json`.
    pub fn dark() -> Self {
        Self {
            bg: rgb(0x161618).into(),
            surface: rgb(0x242428).into(),
            surface_subtle: rgb(0x2c2c32).into(),
            surface_hover: rgb(0x34343c).into(),
            text: rgb(0xf5f5f7).into(),
            text_muted: rgb(0xa1a1aa).into(),
            primary: rgb(0x1a74e2).into(),
            on_primary: rgb(0xffffff).into(),
            border: rgb(0x6e6e77).into(),
            divider: rgb(0x3a3a42).into(),
            focus: rgb(0x4da3ff).into(),
        }
    }

    /// Picks the theme matching the given GPUI window appearance.
    pub fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hsl_to_srgb(color: Hsla) -> (f32, f32, f32) {
        let h = color.h.rem_euclid(1.0);
        let s = color.s.clamp(0.0, 1.0);
        let l = color.l.clamp(0.0, 1.0);
        if s == 0.0 {
            return (l, l, l);
        }
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        let hue_to_rgb = |t: f32| -> f32 {
            let t = t.rem_euclid(1.0);
            if t < 1.0 / 6.0 {
                p + (q - p) * 6.0 * t
            } else if t < 0.5 {
                q
            } else if t < 2.0 / 3.0 {
                p + (q - p) * (2.0 / 3.0 - t) * 6.0
            } else {
                p
            }
        };
        (
            hue_to_rgb(h + 1.0 / 3.0),
            hue_to_rgb(h),
            hue_to_rgb(h - 1.0 / 3.0),
        )
    }

    fn linearize(c: f32) -> f32 {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn relative_luminance(color: Hsla) -> f32 {
        let (r, g, b) = hsl_to_srgb(color);
        0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
    }

    fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn assert_theme_contrast(theme: Theme, label: &str) {
        let text_surface = contrast_ratio(theme.text, theme.surface);
        assert!(text_surface >= 4.5, "{label} text/surface: {text_surface:.2}");

        let muted_surface = contrast_ratio(theme.text_muted, theme.surface);
        assert!(muted_surface >= 4.5, "{label} text_muted/surface: {muted_surface:.2}");

        let muted_subtle = contrast_ratio(theme.text_muted, theme.surface_subtle);
        assert!(muted_subtle >= 4.5, "{label} text_muted/surface_subtle: {muted_subtle:.2}");

        let on_primary = contrast_ratio(theme.on_primary, theme.primary);
        assert!(on_primary >= 4.5, "{label} on_primary/primary: {on_primary:.2}");

        let border_surface = contrast_ratio(theme.border, theme.surface);
        assert!(border_surface >= 3.0, "{label} border/surface: {border_surface:.2}");

        let focus_surface = contrast_ratio(theme.focus, theme.surface);
        assert!(focus_surface >= 3.0, "{label} focus/surface: {focus_surface:.2}");
    }

    #[test]
    fn light_and_dark_themes_meet_wcag_contrast() {
        assert_theme_contrast(Theme::light(), "light");
        assert_theme_contrast(Theme::dark(), "dark");
    }

    #[test]
    fn for_appearance_selects_expected_theme() {
        assert_eq!(Theme::for_appearance(WindowAppearance::Light), Theme::light());
        assert_eq!(Theme::for_appearance(WindowAppearance::VibrantLight), Theme::light());
        assert_eq!(Theme::for_appearance(WindowAppearance::Dark), Theme::dark());
        assert_eq!(Theme::for_appearance(WindowAppearance::VibrantDark), Theme::dark());
    }
}

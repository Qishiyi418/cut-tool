//! Locked **Dark Frosted Glass (Raycast / CleanShot X)** visual design tokens.
//!
//! Shared across `cuttool-capture` (overlay, selection, magnifier, toolbar) and
//! `cuttool-panels` (result cards, in-place overlay, pin window, settings) so
//! every Direct2D / DirectWrite / Win11 Acrylic surface matches pixel-for-pixel.
//!
//! This module has zero external dependencies and uses `const` tokens so colors
//! and metrics incur zero runtime allocation or overhead.

/// Immutable RGBA color token providing both exact 8-bit (`[u8; 4]`) and
/// normalized floating-point (`[f32; 4]`) channels for Direct2D and Win32/DWM.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorToken {
    /// Red channel in `0..=255`.
    pub r: u8,
    /// Green channel in `0..=255`.
    pub g: u8,
    /// Blue channel in `0..=255`.
    pub b: u8,
    /// Alpha channel in `0..=255` (rounded from [`Self::af`]).
    pub a: u8,
    /// Normalized red channel in `0.0..=1.0`.
    pub rf: f32,
    /// Normalized green channel in `0.0..=1.0`.
    pub gf: f32,
    /// Normalized blue channel in `0.0..=1.0`.
    pub bf: f32,
    /// Exact normalized alpha channel in `0.0..=1.0`.
    pub af: f32,
}

impl ColorToken {
    /// Creates an opaque color token from 8-bit RGB channels (`alpha = 1.0`).
    #[inline]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self {
            r,
            g,
            b,
            a: 255,
            rf: (r as f32) / 255.0,
            gf: (g as f32) / 255.0,
            bf: (b as f32) / 255.0,
            af: 1.0,
        }
    }

    /// Creates a color token from 8-bit RGB channels and an exact normalized alpha (`0.0..=1.0`).
    #[inline]
    pub const fn rgba_f32(r: u8, g: u8, b: u8, alpha: f32) -> Self {
        let clamped = if alpha < 0.0 {
            0.0
        } else if alpha > 1.0 {
            1.0
        } else {
            alpha
        };
        let a = (clamped * 255.0 + 0.5) as u8;
        Self {
            r,
            g,
            b,
            a,
            rf: (r as f32) / 255.0,
            gf: (g as f32) / 255.0,
            bf: (b as f32) / 255.0,
            af: clamped,
        }
    }

    /// Creates a color token from 8-bit RGBA channels.
    #[inline]
    pub const fn rgba_u8(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self {
            r,
            g,
            b,
            a,
            rf: (r as f32) / 255.0,
            gf: (g as f32) / 255.0,
            bf: (b as f32) / 255.0,
            af: (a as f32) / 255.0,
        }
    }

    /// Returns `[r, g, b, a]` as 8-bit channels.
    #[inline]
    pub const fn to_rgba_u8(self) -> [u8; 4] {
        [self.r, self.g, self.b, self.a]
    }

    /// Returns `[r, g, b, a]` as normalized floats (`D2D1_COLOR_F` order).
    #[inline]
    pub const fn to_rgba_f32(self) -> [f32; 4] {
        [self.rf, self.gf, self.bf, self.af]
    }

    /// Returns `0xAARRGGBB` (standard ARGB packed integer).
    #[inline]
    pub const fn to_argb_u32(self) -> u32 {
        ((self.a as u32) << 24) | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    /// Returns `0xAABBGGRR` (Win32 `ACCENT_POLICY::GradientColor` Acrylic tint format).
    #[inline]
    pub const fn to_abgr_u32(self) -> u32 {
        ((self.a as u32) << 24) | ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    /// Returns `0x00BBGGRR` (Win32 `COLORREF` / `DWMWA_BORDER_COLOR` format).
    #[inline]
    pub const fn to_colorref(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    /// Returns a copy with a different normalized alpha (`0.0..=1.0`).
    #[inline]
    pub const fn with_alpha(self, alpha: f32) -> Self {
        Self::rgba_f32(self.r, self.g, self.b, alpha)
    }
}

/// Complete Dark Frosted Glass palette.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaletteTokens {
    /// Acrylic backdrop tint `#121418` @ 0.84 alpha.
    pub backdrop_graphite: ColorToken,
    /// Frosted card surface `#1A1D24` @ 0.90 alpha.
    pub surface_card: ColorToken,
    /// Interactive hover surface `#262B35`.
    pub surface_hover: ColorToken,
    /// Active / pressed surface `#2F3644`.
    pub surface_active: ColorToken,
    /// Hairline specular top/outer border `#FFFFFF` @ 0.11 alpha.
    pub border_specular: ColorToken,
    /// Crisp ice-teal focus accent `#5EEAD4`.
    pub accent_focus: ColorToken,
    /// Selection border / handle cyan `#38BDF8`.
    pub accent_selection: ColorToken,
    /// Primary foreground text `#F4F6FA`.
    pub text_primary: ColorToken,
    /// Secondary foreground text `#9AA4B2`.
    pub text_secondary: ColorToken,
    /// Muted hint / metadata text `#647082`.
    pub text_muted: ColorToken,
    /// Success state accent `#34D399`.
    pub status_success: ColorToken,
    /// Warning state accent `#FBBF24`.
    pub status_warning: ColorToken,
    /// Danger / error state accent `#F87171`.
    pub status_danger: ColorToken,
    /// Capture overlay dim mask outside selection `#080A0E` @ 0.56 alpha.
    pub overlay_dim_mask: ColorToken,
}

/// Logical-pixel radii and spacing tokens (baseline 96 DPI).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MetricTokens {
    pub card_radius: f32,
    pub pill_toolbar_radius: f32,
    pub button_radius: f32,
    pub badge_radius: f32,
    pub magnifier_radius: f32,
    pub card_padding: f32,
    pub toolbar_height: f32,
    pub hairline_width: f32,
}

/// Font family tokens for DirectWrite / GDI text rendering on Windows 11.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FontTokens {
    pub primary_ui: &'static str,
    pub primary_ui_fallback: &'static str,
    pub display: &'static str,
    pub monospace: &'static str,
    pub monospace_fallback: &'static str,
}

/// Unified theme bundle combining palette, layout metrics, and typography.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeTokens {
    pub colors: PaletteTokens,
    pub metrics: MetricTokens,
    pub fonts: FontTokens,
}

/// Locked Dark Frosted Glass palette constants.
pub mod colors {
    use super::ColorToken;

    /// `#121418` @ 0.84 alpha (Acrylic backdrop tint).
    pub const BACKDROP_GRAPHITE: ColorToken = ColorToken::rgba_f32(0x12, 0x14, 0x18, 0.84);
    /// `#1A1D24` @ 0.90 alpha (floating card surface).
    pub const SURFACE_CARD: ColorToken = ColorToken::rgba_f32(0x1A, 0x1D, 0x24, 0.90);
    /// `#262B35` (hovered surface / button).
    pub const SURFACE_HOVER: ColorToken = ColorToken::rgb(0x26, 0x2B, 0x35);
    /// `#2F3644` (active / pressed surface).
    pub const SURFACE_ACTIVE: ColorToken = ColorToken::rgb(0x2F, 0x36, 0x44);
    /// `#FFFFFF` @ 0.11 alpha (hairline specular border).
    pub const BORDER_SPECULAR: ColorToken = ColorToken::rgba_f32(0xFF, 0xFF, 0xFF, 0.11);
    /// `#5EEAD4` (crisp ice-teal focus accent).
    pub const ACCENT_FOCUS: ColorToken = ColorToken::rgb(0x5E, 0xEA, 0xD4);
    /// `#38BDF8` (selection rectangle & handle cyan).
    pub const ACCENT_SELECTION: ColorToken = ColorToken::rgb(0x38, 0xBD, 0xF8);
    /// `#F4F6FA` (primary text).
    pub const TEXT_PRIMARY: ColorToken = ColorToken::rgb(0xF4, 0xF6, 0xFA);
    /// `#9AA4B2` (secondary text).
    pub const TEXT_SECONDARY: ColorToken = ColorToken::rgb(0x9A, 0xA4, 0xB2);
    /// `#647082` (muted / caption text).
    pub const TEXT_MUTED: ColorToken = ColorToken::rgb(0x64, 0x70, 0x82);
    /// `#34D399` (success).
    pub const STATUS_SUCCESS: ColorToken = ColorToken::rgb(0x34, 0xD3, 0x99);
    /// `#FBBF24` (warning).
    pub const STATUS_WARNING: ColorToken = ColorToken::rgb(0xFB, 0xBF, 0x24);
    /// `#F87171` (danger / error).
    pub const STATUS_DANGER: ColorToken = ColorToken::rgb(0xF8, 0x71, 0x71);
    /// `#080A0E` @ 0.56 alpha (capture overlay dim mask).
    pub const OVERLAY_DIM_MASK: ColorToken = ColorToken::rgba_f32(0x08, 0x0A, 0x0E, 0.56);
}

/// Locked logical-pixel geometry metrics (baseline 96 DPI).
pub mod metrics {
    pub const BASELINE_DPI: f32 = 96.0;
    pub const CARD_RADIUS: f32 = 14.0;
    pub const PILL_TOOLBAR_RADIUS: f32 = 12.0;
    pub const BUTTON_RADIUS: f32 = 8.0;
    pub const BADGE_RADIUS: f32 = 6.0;
    pub const MAGNIFIER_RADIUS: f32 = 10.0;
    pub const CARD_PADDING: f32 = 16.0;
    pub const TOOLBAR_HEIGHT: f32 = 40.0;
    pub const HAIRLINE_WIDTH: f32 = 1.0;

    /// Converts a logical pixel length at 96 DPI into physical pixels at `dpi`.
    #[inline]
    pub const fn scale_dpi(logical_px: f32, dpi: u32) -> f32 {
        logical_px * ((dpi as f32) / BASELINE_DPI)
    }
}

/// Locked Windows 11 typography families.
pub mod fonts {
    pub const PRIMARY_UI: &str = "Segoe UI Variable Text";
    pub const PRIMARY_UI_FALLBACK: &str = "Microsoft YaHei UI";
    pub const DISPLAY: &str = "Segoe UI Variable Display";
    pub const MONOSPACE: &str = "Cascadia Mono";
    pub const MONOSPACE_FALLBACK: &str = "Consolas";
}

/// Default CutTool v3 **Dark Frosted Glass** theme token bundle.
pub const DARK_FROSTED_GLASS: ThemeTokens = ThemeTokens {
    colors: PaletteTokens {
        backdrop_graphite: colors::BACKDROP_GRAPHITE,
        surface_card: colors::SURFACE_CARD,
        surface_hover: colors::SURFACE_HOVER,
        surface_active: colors::SURFACE_ACTIVE,
        border_specular: colors::BORDER_SPECULAR,
        accent_focus: colors::ACCENT_FOCUS,
        accent_selection: colors::ACCENT_SELECTION,
        text_primary: colors::TEXT_PRIMARY,
        text_secondary: colors::TEXT_SECONDARY,
        text_muted: colors::TEXT_MUTED,
        status_success: colors::STATUS_SUCCESS,
        status_warning: colors::STATUS_WARNING,
        status_danger: colors::STATUS_DANGER,
        overlay_dim_mask: colors::OVERLAY_DIM_MASK,
    },
    metrics: MetricTokens {
        card_radius: metrics::CARD_RADIUS,
        pill_toolbar_radius: metrics::PILL_TOOLBAR_RADIUS,
        button_radius: metrics::BUTTON_RADIUS,
        badge_radius: metrics::BADGE_RADIUS,
        magnifier_radius: metrics::MAGNIFIER_RADIUS,
        card_padding: metrics::CARD_PADDING,
        toolbar_height: metrics::TOOLBAR_HEIGHT,
        hairline_width: metrics::HAIRLINE_WIDTH,
    },
    fonts: FontTokens {
        primary_ui: fonts::PRIMARY_UI,
        primary_ui_fallback: fonts::PRIMARY_UI_FALLBACK,
        display: fonts::DISPLAY,
        monospace: fonts::MONOSPACE,
        monospace_fallback: fonts::MONOSPACE_FALLBACK,
    },
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_frosted_glass_tokens_match_locked_spec() {
        let t = DARK_FROSTED_GLASS;

        assert_eq!(
            t.colors.backdrop_graphite.to_rgba_u8(),
            [0x12, 0x14, 0x18, 214]
        );
        assert!((t.colors.backdrop_graphite.af - 0.84).abs() < 1e-6);
        assert_eq!(t.colors.backdrop_graphite.to_abgr_u32(), 0xD618_1412);

        assert_eq!(t.colors.surface_card.to_rgba_u8(), [0x1A, 0x1D, 0x24, 230]);
        assert!((t.colors.surface_card.af - 0.90).abs() < 1e-6);

        assert_eq!(
            t.colors.border_specular.to_rgba_u8(),
            [0xFF, 0xFF, 0xFF, 28]
        );
        assert!((t.colors.border_specular.af - 0.11).abs() < 1e-6);

        assert_eq!(
            t.colors.overlay_dim_mask.to_rgba_u8(),
            [0x08, 0x0A, 0x0E, 143]
        );
        assert!((t.colors.overlay_dim_mask.af - 0.56).abs() < 1e-6);

        assert_eq!(t.colors.accent_focus.to_colorref(), 0x00D4_EA5E);
        assert_eq!(t.colors.accent_selection.to_argb_u32(), 0xFF38_BDF8);

        assert_eq!(t.metrics.card_radius, 14.0);
        assert_eq!(t.metrics.pill_toolbar_radius, 12.0);
        assert_eq!(t.metrics.button_radius, 8.0);
        assert_eq!(t.metrics.badge_radius, 6.0);
        assert_eq!(t.metrics.magnifier_radius, 10.0);
        assert_eq!(t.metrics.card_padding, 16.0);
        assert_eq!(t.metrics.toolbar_height, 40.0);
        assert_eq!(t.metrics.hairline_width, 1.0);
        assert!((metrics::scale_dpi(16.0, 144) - 24.0).abs() < 1e-5);

        assert_eq!(t.fonts.primary_ui, "Segoe UI Variable Text");
        assert_eq!(t.fonts.primary_ui_fallback, "Microsoft YaHei UI");
        assert_eq!(t.fonts.display, "Segoe UI Variable Display");
        assert_eq!(t.fonts.monospace, "Cascadia Mono");
        assert_eq!(t.fonts.monospace_fallback, "Consolas");
    }
}

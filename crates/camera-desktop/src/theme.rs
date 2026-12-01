//! Prithalize warm studio-craft theme tokens, radii hierarchy, and WCAG AA contrast helpers.

use eframe::egui;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    Dark,
}

impl ThemeMode {
    pub fn toggle(self) -> Self {
        match self {
            ThemeMode::Light => ThemeMode::Dark,
            ThemeMode::Dark => ThemeMode::Light,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Light => "Light mode",
            ThemeMode::Dark => "Dark mode",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            ThemeMode::Light => "Light",
            ThemeMode::Dark => "Dark",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub canvas: egui::Color32,
    pub panel: egui::Color32,
    pub border: egui::Color32,
    pub ink: egui::Color32,
    pub muted: egui::Color32,
    pub primary: egui::Color32,
    pub primary_hover: egui::Color32,
    pub primary_ink: egui::Color32,
    pub accent: egui::Color32,
    pub accent_hover: egui::Color32,
    pub accent_ink: egui::Color32,
    pub graphical_accent: egui::Color32,
    pub secondary_bg: egui::Color32,
    pub secondary_hover: egui::Color32,
    pub focus_stroke: egui::Color32,
    pub cta_focus_stroke: egui::Color32,
    pub viewfinder: egui::Color32,
    pub viewfinder_ink: egui::Color32,
    pub viewfinder_muted: egui::Color32,
    pub error_bg: egui::Color32,
    pub error_border: egui::Color32,
    pub error_ink: egui::Color32,
}

impl Palette {
    pub const fn for_mode(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self {
                canvas: egui::Color32::from_rgb(0xF5, 0xF6, 0xF8),
                panel: egui::Color32::from_rgb(0xFF, 0xFF, 0xFF),
                border: egui::Color32::from_rgb(0xDC, 0xE7, 0xE8),
                ink: egui::Color32::from_rgb(0x1C, 0x2B, 0x22),
                muted: egui::Color32::from_rgb(0x48, 0x61, 0x53),
                primary: egui::Color32::from_rgb(0x2F, 0x52, 0x3E),
                primary_hover: egui::Color32::from_rgb(0x23, 0x3E, 0x2F),
                primary_ink: egui::Color32::from_rgb(0xFF, 0xFF, 0xFF),
                accent: egui::Color32::from_rgb(0xA8, 0x4E, 0x1B),
                accent_hover: egui::Color32::from_rgb(0x8E, 0x40, 0x15),
                accent_ink: egui::Color32::from_rgb(0xFF, 0xFF, 0xFF),
                graphical_accent: egui::Color32::from_rgb(0xCD, 0x69, 0x2C),
                secondary_bg: egui::Color32::from_rgb(0xED, 0xF2, 0xF0),
                secondary_hover: egui::Color32::from_rgb(0xE1, 0xEA, 0xE6),
                focus_stroke: egui::Color32::from_rgb(0x1C, 0x2B, 0x22),
                cta_focus_stroke: egui::Color32::from_rgb(0xCD, 0x69, 0x2C),
                viewfinder: egui::Color32::from_rgb(0x11, 0x1A, 0x15),
                viewfinder_ink: egui::Color32::from_rgb(0xEE, 0xF3, 0xF0),
                viewfinder_muted: egui::Color32::from_rgb(0xC4, 0xD3, 0xCB),
                error_bg: egui::Color32::from_rgb(0xFD, 0xF1, 0xEC),
                error_border: egui::Color32::from_rgb(0xA8, 0x4E, 0x1B),
                error_ink: egui::Color32::from_rgb(0x7C, 0x32, 0x0B),
            },
            ThemeMode::Dark => Self {
                canvas: egui::Color32::from_rgb(0x11, 0x17, 0x14),
                panel: egui::Color32::from_rgb(0x19, 0x22, 0x1D),
                border: egui::Color32::from_rgb(0x29, 0x37, 0x30),
                ink: egui::Color32::from_rgb(0xEE, 0xF3, 0xF0),
                muted: egui::Color32::from_rgb(0xA6, 0xB8, 0xAE),
                primary: egui::Color32::from_rgb(0x3E, 0x70, 0x54),
                primary_hover: egui::Color32::from_rgb(0x31, 0x5B, 0x43),
                primary_ink: egui::Color32::from_rgb(0xFF, 0xFF, 0xFF),
                accent: egui::Color32::from_rgb(0xE0, 0x7B, 0x3C),
                accent_hover: egui::Color32::from_rgb(0xEB, 0x8D, 0x52),
                accent_ink: egui::Color32::from_rgb(0x11, 0x17, 0x14),
                graphical_accent: egui::Color32::from_rgb(0xE0, 0x7B, 0x3C),
                secondary_bg: egui::Color32::from_rgb(0x21, 0x2D, 0x26),
                secondary_hover: egui::Color32::from_rgb(0x2A, 0x3A, 0x31),
                focus_stroke: egui::Color32::from_rgb(0xEE, 0xF3, 0xF0),
                cta_focus_stroke: egui::Color32::from_rgb(0xEE, 0xF3, 0xF0),
                viewfinder: egui::Color32::from_rgb(0x0B, 0x0F, 0x0D),
                viewfinder_ink: egui::Color32::from_rgb(0xEE, 0xF3, 0xF0),
                viewfinder_muted: egui::Color32::from_rgb(0xB8, 0xC9, 0xC0),
                error_bg: egui::Color32::from_rgb(0x2B, 0x1B, 0x17),
                error_border: egui::Color32::from_rgb(0xE0, 0x7B, 0x3C),
                error_ink: egui::Color32::from_rgb(0xF8, 0xDF, 0xD4),
            },
        }
    }
}

/// Apply the Prithalize palette, radii hierarchy, and focus ring styling to `ctx`.
pub fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    let p = Palette::for_mode(mode);
    let mut style = (*ctx.style()).clone();

    let mut visuals = match mode {
        ThemeMode::Light => egui::Visuals::light(),
        ThemeMode::Dark => egui::Visuals::dark(),
    };

    visuals.panel_fill = p.canvas;
    visuals.window_fill = p.panel;
    visuals.extreme_bg_color = p.viewfinder;
    visuals.faint_bg_color = p.secondary_bg;
    visuals.override_text_color = None;
    visuals.window_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.window_corner_radius = egui::CornerRadius::same(8);

    visuals.selection.bg_fill = p.primary;
    visuals.selection.stroke = egui::Stroke::new(2.0_f32, p.focus_stroke);

    visuals.widgets.noninteractive.bg_fill = p.panel;
    visuals.widgets.noninteractive.weak_bg_fill = p.panel;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0_f32, p.ink);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = p.secondary_bg;
    visuals.widgets.inactive.weak_bg_fill = p.secondary_bg;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0_f32, p.ink);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = p.secondary_hover;
    visuals.widgets.hovered.weak_bg_fill = p.secondary_hover;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, p.focus_stroke);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.5_f32, p.ink);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(6);

    visuals.widgets.active.bg_fill = p.secondary_hover;
    visuals.widgets.active.weak_bg_fill = p.secondary_hover;
    visuals.widgets.active.bg_stroke = egui::Stroke::new(2.0_f32, p.focus_stroke);
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.5_f32, p.ink);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(6);

    visuals.widgets.open.bg_fill = p.panel;
    visuals.widgets.open.weak_bg_fill = p.panel;
    visuals.widgets.open.bg_stroke = egui::Stroke::new(1.0_f32, p.border);
    visuals.widgets.open.fg_stroke = egui::Stroke::new(1.0_f32, p.ink);
    visuals.widgets.open.corner_radius = egui::CornerRadius::same(6);

    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 7.0);
    ctx.set_style(style);
}

#[cfg(test)]
fn srgb_to_linear(channel: u8) -> f64 {
    let cs = f64::from(channel) / 255.0;
    if cs <= 0.04045 {
        cs / 12.92
    } else {
        ((cs + 0.055) / 1.055).powf(2.4)
    }
}

#[cfg(test)]
fn relative_luminance(color: egui::Color32) -> f64 {
    0.2126 * srgb_to_linear(color.r())
        + 0.7152 * srgb_to_linear(color.g())
        + 0.0722 * srgb_to_linear(color.b())
}

#[cfg(test)]
pub fn contrast_ratio(fg: egui::Color32, bg: egui::Color32) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (bright, dark) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (bright + 0.05) / (dark + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_aa(label: &str, mode: ThemeMode, fg: egui::Color32, bg: egui::Color32) {
        let ratio = contrast_ratio(fg, bg);
        assert!(
            ratio >= 4.5,
            "{mode:?} {label} contrast {ratio:.2}:1 is below WCAG AA 4.5:1"
        );
    }

    #[test]
    fn light_and_dark_palettes_meet_wcag_aa_contrast() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let p = Palette::for_mode(mode);
            assert_aa("ink on canvas", mode, p.ink, p.canvas);
            assert_aa("ink on panel", mode, p.ink, p.panel);
            assert_aa("muted on canvas", mode, p.muted, p.canvas);
            assert_aa("muted on panel", mode, p.muted, p.panel);
            assert_aa("ink on secondary_bg", mode, p.ink, p.secondary_bg);
            assert_aa("muted on secondary_bg", mode, p.muted, p.secondary_bg);
            assert_aa("ink on secondary_hover", mode, p.ink, p.secondary_hover);
            assert_aa("primary_ink on primary", mode, p.primary_ink, p.primary);
            assert_aa(
                "primary_ink on primary_hover",
                mode,
                p.primary_ink,
                p.primary_hover,
            );
            assert_aa("accent_ink on accent", mode, p.accent_ink, p.accent);
            assert_aa(
                "accent_ink on accent_hover",
                mode,
                p.accent_ink,
                p.accent_hover,
            );
            assert_aa(
                "viewfinder_ink on viewfinder",
                mode,
                p.viewfinder_ink,
                p.viewfinder,
            );
            assert_aa(
                "viewfinder_muted on viewfinder",
                mode,
                p.viewfinder_muted,
                p.viewfinder,
            );
            assert_aa("error_ink on error_bg", mode, p.error_ink, p.error_bg);
        }
    }

    #[test]
    fn focus_strokes_are_distinct_from_cta_fills_and_meet_graphical_contrast() {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let p = Palette::for_mode(mode);
            for focus in [p.focus_stroke, p.cta_focus_stroke] {
                assert_ne!(focus, p.primary, "{mode:?} focus matches primary fill");
                assert_ne!(
                    focus, p.primary_hover,
                    "{mode:?} focus matches primary_hover fill"
                );
                assert_ne!(focus, p.accent, "{mode:?} focus matches accent fill");
                assert_ne!(
                    focus, p.accent_hover,
                    "{mode:?} focus matches accent_hover fill"
                );
                assert_ne!(
                    focus, p.secondary_bg,
                    "{mode:?} focus matches secondary_bg fill"
                );
                let on_canvas = contrast_ratio(focus, p.canvas);
                assert!(
                    on_canvas >= 3.0,
                    "{mode:?} focus stroke contrast on canvas {on_canvas:.2}:1 < 3.0:1"
                );
                let on_panel = contrast_ratio(focus, p.panel);
                assert!(
                    on_panel >= 3.0,
                    "{mode:?} focus stroke contrast on panel {on_panel:.2}:1 < 3.0:1"
                );
            }
        }
    }
}

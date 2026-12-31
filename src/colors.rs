//! The color styles of the app.

use eframe::egui;
use egui::{Color32, CornerRadius, Stroke, Theme, ThemePreference, Visuals};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Colors {
    /// Light or dark, as the system is.
    #[default]
    System,
    Light,
    Dark,
    BlueLight,
    BlueDark,
    GreenDark,
    WarmLight,
    HighContrast,
}

/// What a style changes in egui's own light or dark look.
struct Palette {
    panel: Color32,
    window: Color32,
    /// Behind tables and text fields.
    extreme: Color32,
    faint: Color32,
    /// Buttons, at rest, under the pointer, and pressed.
    inactive: Color32,
    hovered: Color32,
    active: Color32,
    selection: Color32,
    /// Text on the selection.
    selected_text: Color32,
    link: Color32,
    /// Borders, and lines between parts.
    line: Color32,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

const BLUE_LIGHT: Palette = Palette {
    panel: rgb(232, 239, 248),
    window: rgb(240, 245, 252),
    extreme: rgb(255, 255, 255),
    faint: rgb(222, 231, 244),
    inactive: rgb(210, 222, 240),
    hovered: rgb(192, 208, 232),
    active: rgb(165, 188, 224),
    selection: rgb(150, 195, 245),
    selected_text: rgb(0, 50, 110),
    link: rgb(0, 90, 190),
    line: rgb(170, 186, 210),
};

const BLUE_DARK: Palette = Palette {
    panel: rgb(24, 30, 42),
    window: rgb(28, 35, 48),
    extreme: rgb(12, 16, 24),
    faint: rgb(32, 40, 54),
    inactive: rgb(44, 56, 76),
    hovered: rgb(58, 74, 100),
    active: rgb(70, 90, 124),
    selection: rgb(30, 90, 160),
    selected_text: rgb(220, 235, 255),
    link: rgb(110, 180, 255),
    line: rgb(60, 74, 98),
};

const GREEN_DARK: Palette = Palette {
    panel: rgb(24, 34, 28),
    window: rgb(28, 40, 32),
    extreme: rgb(12, 20, 15),
    faint: rgb(32, 46, 37),
    inactive: rgb(44, 64, 50),
    hovered: rgb(58, 84, 66),
    active: rgb(70, 100, 80),
    selection: rgb(30, 110, 70),
    selected_text: rgb(220, 255, 230),
    link: rgb(110, 210, 150),
    line: rgb(60, 84, 68),
};

/// Cream, like old paper.
const WARM_LIGHT: Palette = Palette {
    panel: rgb(245, 238, 222),
    window: rgb(250, 244, 230),
    extreme: rgb(255, 252, 244),
    faint: rgb(236, 227, 207),
    inactive: rgb(228, 216, 192),
    hovered: rgb(216, 202, 174),
    active: rgb(196, 178, 146),
    selection: rgb(230, 190, 130),
    selected_text: rgb(80, 40, 0),
    link: rgb(150, 70, 20),
    line: rgb(196, 180, 150),
};

const HIGH_CONTRAST: Palette = Palette {
    panel: rgb(0, 0, 0),
    window: rgb(10, 10, 10),
    extreme: rgb(0, 0, 0),
    faint: rgb(22, 22, 22),
    inactive: rgb(40, 40, 40),
    hovered: rgb(70, 70, 70),
    active: rgb(100, 100, 100),
    selection: rgb(0, 90, 200),
    selected_text: Color32::WHITE,
    link: rgb(120, 200, 255),
    line: rgb(200, 200, 200),
};

impl Colors {
    /// In the order of the menu.
    pub const ALL: [Self; 8] = [
        Self::System,
        Self::Light,
        Self::Dark,
        Self::BlueLight,
        Self::BlueDark,
        Self::GreenDark,
        Self::WarmLight,
        Self::HighContrast,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::System => "As the system",
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::BlueLight => "Blue light",
            Self::BlueDark => "Blue dark",
            Self::GreenDark => "Green dark",
            Self::WarmLight => "Warm light",
            Self::HighContrast => "High contrast",
        }
    }

    /// Its name in the settings file.
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::BlueLight => "blue-light",
            Self::BlueDark => "blue-dark",
            Self::GreenDark => "green-dark",
            Self::WarmLight => "warm-light",
            Self::HighContrast => "high-contrast",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|colors| colors.key() == key)
    }

    fn palette(self) -> Option<&'static Palette> {
        match self {
            Self::System | Self::Light | Self::Dark => None,
            Self::BlueLight => Some(&BLUE_LIGHT),
            Self::BlueDark => Some(&BLUE_DARK),
            Self::GreenDark => Some(&GREEN_DARK),
            Self::WarmLight => Some(&WARM_LIGHT),
            Self::HighContrast => Some(&HIGH_CONTRAST),
        }
    }

    /// Shows the app in these colors.
    pub fn apply(self, ctx: &egui::Context) {
        let theme = match self {
            Self::System => ThemePreference::System,
            Self::Light | Self::BlueLight | Self::WarmLight => ThemePreference::Light,
            Self::Dark | Self::BlueDark | Self::GreenDark | Self::HighContrast => {
                ThemePreference::Dark
            }
        };
        // Only one of the two is shown, unless the system chooses, which has no
        // palette.
        for (of, mut visuals) in [
            (Theme::Light, Visuals::light()),
            (Theme::Dark, Visuals::dark()),
        ] {
            if let Some(palette) = self.palette() {
                tint(&mut visuals, palette);
            }
            if self == Self::HighContrast {
                sharpen(&mut visuals);
            }
            less_round(&mut visuals);
            ctx.set_visuals_of(of, visuals);
        }
        ctx.set_theme(theme);
    }
}

/// Less round than egui's own, most of all for the menus.
fn less_round(visuals: &mut Visuals) {
    visuals.menu_corner_radius = CornerRadius::same(4);
    let widgets = &mut visuals.widgets;
    for widget in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(2);
    }
}

fn tint(visuals: &mut Visuals, palette: &Palette) {
    visuals.panel_fill = palette.panel;
    visuals.window_fill = palette.window;
    visuals.extreme_bg_color = palette.extreme;
    visuals.faint_bg_color = palette.faint;
    visuals.hyperlink_color = palette.link;
    visuals.selection.bg_fill = palette.selection;
    visuals.selection.stroke.color = palette.selected_text;
    visuals.window_stroke.color = palette.line;
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = palette.window;
    widgets.noninteractive.weak_bg_fill = palette.window;
    widgets.noninteractive.bg_stroke.color = palette.line;
    widgets.inactive.bg_fill = palette.inactive;
    widgets.inactive.weak_bg_fill = palette.inactive;
    widgets.hovered.bg_fill = palette.hovered;
    widgets.hovered.weak_bg_fill = palette.hovered;
    widgets.active.bg_fill = palette.active;
    widgets.active.weak_bg_fill = palette.active;
    widgets.open.bg_fill = palette.window;
    widgets.open.weak_bg_fill = palette.inactive;
}

/// White text, and a border around every button.
fn sharpen(visuals: &mut Visuals) {
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.fg_stroke.color = Color32::from_gray(235);
    widgets.inactive.fg_stroke.color = Color32::WHITE;
    widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_gray(170));
    widgets.hovered.fg_stroke.color = Color32::WHITE;
    widgets.hovered.bg_stroke = Stroke::new(1.5, Color32::WHITE);
    widgets.active.fg_stroke.color = Color32::WHITE;
    widgets.open.fg_stroke.color = Color32::WHITE;
}

use backitup_core::{ThemePreference, WindowMaterial};
use eframe::egui::{
    self, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Shadow, Stroke, TextStyle, Visuals,
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Palette {
    pub is_dark: bool,
    /// Window wash: what shows behind the title bar and sidebar.
    pub bg: Color32,
    /// The content sheet beside the sidebar.
    pub panel: Color32,
    /// Cards.
    pub surface: Color32,
    pub surface_alt: Color32,
    pub surface_hover: Color32,
    pub surface_active: Color32,
    pub input_bg: Color32,
    /// Menus, dialogs and toasts. Nearly opaque so text never shows through.
    pub popup: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub text_faint: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub on_accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub shadow: Shadow,
}

/// The Windows accent shade for each theme.
#[derive(Clone, Copy, Debug)]
pub struct Accent {
    pub on_dark: Color32,
    pub on_light: Color32,
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    // egui's `from_rgba_unmultiplied` premultiplies in linear light, which turns
    // a faint white wash into a solid grey. Premultiply the raw values instead.
    let scale = |channel: u8| ((u16::from(channel) * u16::from(a) + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(scale(r), scale(g), scale(b), a)
}

fn white(alpha: u8) -> Color32 {
    rgba(255, 255, 255, alpha)
}

fn black(alpha: u8) -> Color32 {
    rgba(0, 0, 0, alpha)
}

fn grey(value: u8) -> Color32 {
    Color32::from_rgb(value, value, value)
}

/// An opaque colour at the given opacity.
pub fn tint(color: Color32, alpha: u8) -> Color32 {
    rgba(color.r(), color.g(), color.b(), alpha)
}

impl Palette {
    /// Colours follow RustyFiles: neutral greys, thin translucent borders and
    /// the Windows accent colour. `accent` is `None` when Windows has none.
    pub fn for_theme(
        theme: ThemePreference,
        material: Option<WindowMaterial>,
        accent: Option<Accent>,
    ) -> Self {
        let mut palette = match theme {
            ThemePreference::Dark => Self::dark(accent),
            ThemePreference::Light => Self::light(accent),
        };
        // Only the two large washes change with the material, so cards and
        // text look the same in all three. `None` means Windows offers no
        // backdrop, so the window stays opaque.
        let (bg, panel) = match (palette.is_dark, material) {
            (_, None | Some(WindowMaterial::Solid)) => (palette.bg, palette.panel),
            (true, Some(WindowMaterial::Mica)) => (rgba(32, 32, 32, 102), rgba(20, 20, 20, 115)),
            (true, Some(WindowMaterial::Acrylic)) => (rgba(32, 32, 32, 140), rgba(20, 20, 20, 130)),
            (true, Some(WindowMaterial::Glass)) => (rgba(32, 32, 32, 36), rgba(20, 20, 20, 50)),
            (false, Some(WindowMaterial::Mica)) => (rgba(243, 243, 243, 77), white(128)),
            (false, Some(WindowMaterial::Acrylic)) => (rgba(243, 243, 243, 140), white(140)),
            (false, Some(WindowMaterial::Glass)) => (rgba(243, 243, 243, 36), white(77)),
        };
        palette.bg = bg;
        palette.panel = panel;
        palette
    }

    fn dark(accent: Option<Accent>) -> Self {
        let accent = accent.map_or(Color32::from_rgb(0x60, 0xCD, 0xFF), |a| a.on_dark);
        let danger = Color32::from_rgb(0xFF, 0x99, 0xA4);
        let success = Color32::from_rgb(0x6C, 0xCB, 0x5F);
        let warning = Color32::from_rgb(0xFC, 0xE1, 0x00);
        Self {
            is_dark: true,
            bg: grey(0x20),
            panel: grey(0x19),
            surface: white(13),
            surface_alt: white(8),
            surface_hover: white(21),
            surface_active: white(28),
            input_bg: black(60),
            popup: rgba(0x2C, 0x2C, 0x2C, 250),
            border: white(20),
            border_strong: white(40),
            text: white(240),
            text_muted: white(179),
            text_faint: white(117),
            accent,
            accent_hover: tint(accent, 230),
            accent_soft: tint(accent, 36),
            on_accent: black(230),
            success,
            warning,
            danger,
            danger_soft: tint(danger, 28),
            shadow: Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: black(110),
            },
        }
    }

    fn light(accent: Option<Accent>) -> Self {
        let accent = accent.map_or(Color32::from_rgb(0x00, 0x5F, 0xB8), |a| a.on_light);
        let danger = Color32::from_rgb(0xC4, 0x2B, 0x1C);
        let success = Color32::from_rgb(0x0F, 0x7B, 0x0F);
        let warning = Color32::from_rgb(0x9D, 0x5D, 0x00);
        Self {
            is_dark: false,
            bg: grey(0xF3),
            panel: grey(0xF9),
            surface: white(204),
            surface_alt: black(6),
            surface_hover: black(10),
            surface_active: black(20),
            input_bg: white(217),
            popup: rgba(0xF9, 0xF9, 0xF9, 250),
            border: black(20),
            border_strong: black(42),
            text: black(230),
            text_muted: black(158),
            text_faint: black(115),
            accent,
            accent_hover: tint(accent, 230),
            accent_soft: tint(accent, 26),
            on_accent: Color32::WHITE,
            success,
            warning,
            danger,
            danger_soft: tint(danger, 22),
            shadow: Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: black(36),
            },
        }
    }
}

pub const FONT_REGULAR: &str = "InstrumentSans-Regular";
pub const FONT_MEDIUM: &str = "InstrumentSans-Medium";
pub const FONT_SEMIBOLD: &str = "InstrumentSans-SemiBold";
pub const FONT_BOLD: &str = "InstrumentSans-Bold";

pub fn family_named(name: &str) -> FontFamily {
    FontFamily::Name(Arc::from(name))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, family_named("Medium"))
}

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, family_named("SemiBold"))
}

pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    for (key, bytes) in [
        (
            FONT_REGULAR,
            include_bytes!("../assets/fonts/InstrumentSans-Regular.ttf").as_slice(),
        ),
        (
            FONT_MEDIUM,
            include_bytes!("../assets/fonts/InstrumentSans-Medium.ttf").as_slice(),
        ),
        (
            FONT_SEMIBOLD,
            include_bytes!("../assets/fonts/InstrumentSans-SemiBold.ttf").as_slice(),
        ),
        (
            FONT_BOLD,
            include_bytes!("../assets/fonts/InstrumentSans-Bold.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(key.to_string(), Arc::new(FontData::from_static(bytes)));
    }
    let mut proportional = vec![FONT_REGULAR.to_string()];
    if let Some(existing) = fonts.families.get(&FontFamily::Proportional) {
        proportional.extend(existing.iter().cloned());
    }
    fonts
        .families
        .insert(FontFamily::Proportional, proportional);
    for (family, key) in [
        ("Medium", FONT_MEDIUM),
        ("SemiBold", FONT_SEMIBOLD),
        ("Bold", FONT_BOLD),
    ] {
        let mut list = vec![key.to_string()];
        if let Some(existing) = fonts.families.get(&FontFamily::Proportional) {
            list.extend(
                existing
                    .iter()
                    .filter(|item| *item != FONT_REGULAR)
                    .cloned(),
            );
        }
        fonts.families.insert(family_named(family), list);
    }
    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &Context, palette: &Palette, dark_mode: bool) {
    let mut visuals = if dark_mode {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.override_text_color = Some(palette.text);
    visuals.panel_fill = palette.bg;
    visuals.window_fill = palette.popup;
    visuals.window_stroke = Stroke::new(1.0_f32, palette.border_strong);
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.window_shadow = palette.shadow;
    visuals.popup_shadow = palette.shadow;
    visuals.menu_corner_radius = CornerRadius::same(8);
    visuals.faint_bg_color = palette.surface_alt;
    visuals.extreme_bg_color = palette.input_bg;
    visuals.code_bg_color = palette.surface_active;
    visuals.hyperlink_color = palette.accent;
    visuals.selection.bg_fill = palette.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.accent);

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = palette.surface;
    widgets.noninteractive.weak_bg_fill = palette.surface;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, palette.text_muted);
    widgets.noninteractive.corner_radius = CornerRadius::same(4);
    widgets.inactive.bg_fill = palette.surface;
    widgets.inactive.weak_bg_fill = palette.surface;
    widgets.inactive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.inactive.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.inactive.corner_radius = CornerRadius::same(4);
    widgets.hovered.bg_fill = palette.surface_hover;
    widgets.hovered.weak_bg_fill = palette.surface_hover;
    widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.hovered.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.hovered.corner_radius = CornerRadius::same(4);
    widgets.active.bg_fill = palette.surface_active;
    widgets.active.weak_bg_fill = palette.surface_active;
    widgets.active.bg_stroke = Stroke::new(1.0_f32, palette.accent);
    widgets.active.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.active.corner_radius = CornerRadius::same(4);
    widgets.open.bg_fill = palette.surface_hover;
    widgets.open.weak_bg_fill = palette.surface_hover;
    widgets.open.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.open.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.open.corner_radius = CornerRadius::same(4);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size = egui::vec2(36.0, 30.0);
    style.spacing.indent = 16.0;
    style.spacing.window_margin = Margin::same(18);
    style.spacing.scroll.bar_width = 7.0;
    style.spacing.scroll.floating = true;
    style.spacing.scroll.bar_inner_margin = 2.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.text_styles.insert(TextStyle::Heading, semibold(20.0));
    style.text_styles.insert(TextStyle::Body, regular(14.0));
    style.text_styles.insert(TextStyle::Button, medium(13.5));
    style.text_styles.insert(TextStyle::Small, regular(12.0));
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(13.0, FontFamily::Monospace),
    );
    ctx.set_style(style);
    ctx.set_theme(if dark_mode {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
}

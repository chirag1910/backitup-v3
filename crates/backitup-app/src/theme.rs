use backitup_core::{ThemePreference, WindowMaterial};
use eframe::egui::{
    self, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin,
    Shadow, Stroke, TextStyle, Visuals,
};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Palette {
    pub is_dark: bool,
    pub material: WindowMaterial,
    pub bg: Color32,
    pub panel: Color32,
    pub surface: Color32,
    pub surface_alt: Color32,
    pub surface_hover: Color32,
    pub surface_active: Color32,
    pub input_bg: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text_muted: Color32,
    pub text_faint: Color32,
    pub orange: Color32,
    pub orange_hover: Color32,
    pub orange_soft: Color32,
    pub on_accent: Color32,
    pub lavender: Color32,
    pub lavender_soft: Color32,
    pub success: Color32,
    pub success_soft: Color32,
    pub warning: Color32,
    pub warning_soft: Color32,
    pub danger: Color32,
    pub danger_soft: Color32,
    pub shadow: Shadow,
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            is_dark: true,
            material: WindowMaterial::Solid,
            bg: Color32::from_rgb(13, 13, 16),
            panel: Color32::from_rgb(20, 20, 24),
            surface: Color32::from_rgb(27, 27, 32),
            surface_alt: Color32::from_rgb(23, 23, 28),
            surface_hover: Color32::from_rgb(36, 36, 43),
            surface_active: Color32::from_rgb(43, 43, 52),
            input_bg: Color32::from_rgb(16, 16, 20),
            border: Color32::from_rgb(43, 43, 51),
            border_strong: Color32::from_rgb(64, 64, 76),
            text: Color32::from_rgb(244, 242, 247),
            text_muted: Color32::from_rgb(160, 158, 173),
            text_faint: Color32::from_rgb(112, 110, 126),
            orange: Color32::from_rgb(255, 106, 26),
            orange_hover: Color32::from_rgb(255, 132, 62),
            orange_soft: Color32::from_rgba_unmultiplied(255, 106, 26, 28),
            on_accent: Color32::from_rgb(26, 12, 4),
            lavender: Color32::from_rgb(188, 166, 255),
            lavender_soft: Color32::from_rgba_unmultiplied(188, 166, 255, 24),
            success: Color32::from_rgb(79, 209, 161),
            success_soft: Color32::from_rgba_unmultiplied(79, 209, 161, 24),
            warning: Color32::from_rgb(244, 184, 96),
            warning_soft: Color32::from_rgba_unmultiplied(244, 184, 96, 24),
            danger: Color32::from_rgb(255, 114, 114),
            danger_soft: Color32::from_rgba_unmultiplied(255, 114, 114, 24),
            shadow: Shadow {
                offset: [0, 10],
                blur: 28,
                spread: 0,
                color: Color32::from_black_alpha(105),
            },
        }
    }

    pub fn light() -> Self {
        Self {
            is_dark: false,
            material: WindowMaterial::Solid,
            bg: Color32::from_rgb(239, 238, 243),
            panel: Color32::from_rgb(252, 251, 253),
            surface: Color32::from_rgb(255, 255, 255),
            surface_alt: Color32::from_rgb(246, 245, 249),
            surface_hover: Color32::from_rgb(239, 238, 245),
            surface_active: Color32::from_rgb(228, 225, 238),
            input_bg: Color32::from_rgb(248, 247, 250),
            border: Color32::from_rgb(222, 220, 230),
            border_strong: Color32::from_rgb(194, 190, 204),
            text: Color32::from_rgb(28, 27, 35),
            text_muted: Color32::from_rgb(98, 96, 112),
            text_faint: Color32::from_rgb(138, 135, 153),
            orange: Color32::from_rgb(238, 91, 16),
            orange_hover: Color32::from_rgb(255, 112, 36),
            orange_soft: Color32::from_rgba_unmultiplied(238, 91, 16, 24),
            on_accent: Color32::from_rgb(255, 250, 245),
            lavender: Color32::from_rgb(106, 78, 190),
            lavender_soft: Color32::from_rgba_unmultiplied(106, 78, 190, 22),
            success: Color32::from_rgb(21, 137, 96),
            success_soft: Color32::from_rgba_unmultiplied(21, 137, 96, 22),
            warning: Color32::from_rgb(166, 99, 8),
            warning_soft: Color32::from_rgba_unmultiplied(166, 99, 8, 22),
            danger: Color32::from_rgb(196, 50, 58),
            danger_soft: Color32::from_rgba_unmultiplied(196, 50, 58, 22),
            shadow: Shadow {
                offset: [0, 10],
                blur: 28,
                spread: 0,
                color: Color32::from_black_alpha(30),
            },
        }
    }

    pub fn for_theme(theme: ThemePreference, material: WindowMaterial) -> Self {
        let mut palette = match theme {
            ThemePreference::Dark => Self::dark(),
            ThemePreference::Light => Self::light(),
        };
        palette.material = material;
        if material != WindowMaterial::Solid {
            palette.apply_material(material);
        }
        palette
    }

    /// The Solid palette keeps its opaque, high-contrast surfaces. Mica Alt and
    /// Glass use the translucent washes from RustyFiles' material system while
    /// leaving BackItUp's own text and accent palette untouched. The actual
    /// backdrop is applied through DWM in `platform.rs`; these alpha values
    /// are the wash painted over it.
    fn apply_material(&mut self, material: WindowMaterial) {
        let (bg, panel, surface, surface_alt, hover, active, input, border, border_strong) =
            match (self.is_dark, material) {
                (true, WindowMaterial::MicaAlt) => (
                    rgba(0x20, 0x20, 0x20, 189),
                    rgba(0x14, 0x14, 0x14, 115),
                    rgba(0xFF, 0xFF, 0xFF, 22),
                    rgba(0xFF, 0xFF, 0xFF, 12),
                    rgba(0xFF, 0xFF, 0xFF, 32),
                    rgba(0xFF, 0xFF, 0xFF, 40),
                    rgba(0x0E, 0x0E, 0x11, 150),
                    rgba(0xFF, 0xFF, 0xFF, 30),
                    rgba(0xFF, 0xFF, 0xFF, 58),
                ),
                (true, WindowMaterial::Glass) => (
                    rgba(0x20, 0x20, 0x20, 115),
                    rgba(0x14, 0x14, 0x14, 60),
                    rgba(0xFF, 0xFF, 0xFF, 26),
                    rgba(0xFF, 0xFF, 0xFF, 15),
                    rgba(0xFF, 0xFF, 0xFF, 38),
                    rgba(0xFF, 0xFF, 0xFF, 48),
                    rgba(0x0D, 0x0D, 0x10, 125),
                    rgba(0xFF, 0xFF, 0xFF, 38),
                    rgba(0xFF, 0xFF, 0xFF, 70),
                ),
                (false, WindowMaterial::MicaAlt) => (
                    rgba(0xF3, 0xF3, 0xF3, 189),
                    rgba(0xFF, 0xFF, 0xFF, 128),
                    rgba(0xFF, 0xFF, 0xFF, 184),
                    rgba(0xFF, 0xFF, 0xFF, 120),
                    rgba(0xF9, 0xF9, 0xF9, 210),
                    rgba(0xE4, 0xE1, 0xEE, 225),
                    rgba(0xFF, 0xFF, 0xFF, 190),
                    rgba(0x00, 0x00, 0x00, 26),
                    rgba(0x00, 0x00, 0x00, 52),
                ),
                (false, WindowMaterial::Glass) => (
                    rgba(0xF3, 0xF3, 0xF3, 115),
                    rgba(0xFF, 0xFF, 0xFF, 88),
                    rgba(0xFF, 0xFF, 0xFF, 158),
                    rgba(0xFF, 0xFF, 0xFF, 92),
                    rgba(0xF9, 0xF9, 0xF9, 190),
                    rgba(0xE4, 0xE1, 0xEE, 205),
                    rgba(0xFF, 0xFF, 0xFF, 160),
                    rgba(0x00, 0x00, 0x00, 30),
                    rgba(0x00, 0x00, 0x00, 60),
                ),
                _ => unreachable!("Solid bypasses material washes"),
            };
        self.bg = bg;
        self.panel = panel;
        self.surface = surface;
        self.surface_alt = surface_alt;
        self.surface_hover = hover;
        self.surface_active = active;
        self.input_bg = input;
        self.border = border;
        self.border_strong = border_strong;
    }
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(r, g, b, a)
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
    visuals.window_fill = palette.surface;
    visuals.window_stroke = Stroke::new(1.0_f32, palette.border_strong);
    visuals.window_corner_radius = CornerRadius::same(16);
    visuals.window_shadow = palette.shadow;
    visuals.popup_shadow = palette.shadow;
    visuals.menu_corner_radius = CornerRadius::same(12);
    visuals.faint_bg_color = palette.surface_alt;
    visuals.extreme_bg_color = palette.input_bg;
    visuals.code_bg_color = palette.surface_active;
    visuals.hyperlink_color = palette.lavender;
    visuals.selection.bg_fill = palette.lavender_soft;
    visuals.selection.stroke = Stroke::new(1.0_f32, palette.lavender);

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = palette.surface;
    widgets.noninteractive.weak_bg_fill = palette.surface;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, palette.text_muted);
    widgets.noninteractive.corner_radius = CornerRadius::same(10);
    widgets.inactive.bg_fill = palette.surface;
    widgets.inactive.weak_bg_fill = palette.surface;
    widgets.inactive.bg_stroke = Stroke::new(1.0_f32, palette.border);
    widgets.inactive.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.inactive.corner_radius = CornerRadius::same(10);
    widgets.hovered.bg_fill = palette.surface_hover;
    widgets.hovered.weak_bg_fill = palette.surface_hover;
    widgets.hovered.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.hovered.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.hovered.corner_radius = CornerRadius::same(10);
    widgets.active.bg_fill = palette.surface_active;
    widgets.active.weak_bg_fill = palette.surface_active;
    widgets.active.bg_stroke = Stroke::new(1.0_f32, palette.orange);
    widgets.active.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.active.corner_radius = CornerRadius::same(10);
    widgets.open.bg_fill = palette.surface_hover;
    widgets.open.weak_bg_fill = palette.surface_hover;
    widgets.open.bg_stroke = Stroke::new(1.0_f32, palette.border_strong);
    widgets.open.fg_stroke = Stroke::new(1.0_f32, palette.text);
    widgets.open.corner_radius = CornerRadius::same(10);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(14.0, 8.0);
    style.spacing.interact_size = egui::vec2(36.0, 34.0);
    style.spacing.indent = 16.0;
    style.spacing.window_margin = Margin::same(18);
    style.spacing.scroll.bar_width = 7.0;
    style.spacing.scroll.floating = false;
    style.spacing.scroll.bar_inner_margin = 2.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.text_styles.insert(TextStyle::Heading, semibold(26.0));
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

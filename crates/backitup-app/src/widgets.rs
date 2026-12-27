use crate::icons::{paint_icon, Icon};
use crate::theme::{self, Palette};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, Frame, Margin, Response, RichText, Sense, Stroke,
    StrokeKind, TextEdit, Ui, Vec2,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Danger,
    Link,
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::same(18))
}

pub fn inset_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.surface_alt)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(14))
}

fn button_colors(
    p: &Palette,
    kind: ButtonKind,
    hovered: bool,
    pressed: bool,
) -> (Color32, Color32, Option<Color32>) {
    match kind {
        ButtonKind::Primary => {
            let fill = if pressed {
                p.orange
            } else if hovered {
                p.orange_hover
            } else {
                p.orange
            };
            (fill, p.on_accent, None)
        }
        ButtonKind::Secondary => {
            let fill = if pressed {
                p.surface_active
            } else if hovered {
                p.surface_hover
            } else {
                p.surface
            };
            let border = if hovered { p.border_strong } else { p.border };
            (fill, p.text, Some(border))
        }
        ButtonKind::Ghost => {
            let fill = if hovered {
                p.surface_hover
            } else {
                Color32::TRANSPARENT
            };
            (fill, if hovered { p.text } else { p.text_muted }, None)
        }
        ButtonKind::Danger => {
            let fill = if hovered {
                Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 42)
            } else {
                p.danger_soft
            };
            let border =
                Color32::from_rgba_unmultiplied(p.danger.r(), p.danger.g(), p.danger.b(), 90);
            (fill, p.danger, Some(border))
        }
        ButtonKind::Link => {
            let fill = if hovered {
                p.surface_hover
            } else {
                Color32::TRANSPARENT
            };
            (fill, p.lavender, None)
        }
    }
}

pub fn button_sized(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    kind: ButtonKind,
    width: f32,
    height: f32,
    font_size: f32,
    enabled: bool,
) -> Response {
    let font = theme::medium(font_size);
    let text_width = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font.clone(), p.text)
        .size()
        .x;
    let icon_space = if icon.is_some() { 19.0 } else { 0.0 };
    let desired_width = if width.is_finite() {
        width
    } else {
        text_width + icon_space + 30.0
    };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(desired_width, height), sense);
    let hovered = enabled && response.hovered();
    let pressed = enabled && response.is_pointer_button_down_on();
    let (fill, mut text_color, border) = button_colors(p, kind, hovered, pressed);
    if !enabled {
        text_color = p.text_faint;
    }
    let corner = CornerRadius::same((height * 0.28).round().clamp(6.0, 12.0) as u8);
    if fill.a() > 0 {
        ui.painter().rect_filled(rect, corner, fill);
    }
    if let Some(border) = border {
        let stroke_color = if enabled { border } else { p.border };
        ui.painter().rect_stroke(
            rect,
            corner,
            Stroke::new(1.0_f32, stroke_color),
            StrokeKind::Inside,
        );
    }
    let content_width = text_width + icon_space;
    let start_x = rect.center().x - content_width / 2.0;
    if let Some(icon) = icon {
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(start_x + 8.0, rect.center().y),
            Vec2::splat((font_size + 3.0).min(18.0)),
        );
        paint_icon(ui.painter(), icon, icon_rect, text_color);
    }
    ui.painter().text(
        egui::pos2(start_x + icon_space, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font,
        text_color,
    );
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    button_sized(ui, p, label, icon, kind, f32::INFINITY, 36.0, 13.5, enabled)
}

pub fn small_button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    button_sized(ui, p, label, icon, kind, f32::INFINITY, 30.0, 12.5, enabled)
}

pub fn button_full(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    let width = ui.available_width();
    button_sized(ui, p, label, icon, kind, width, 36.0, 13.5, enabled)
}

pub fn icon_button(ui: &mut Ui, p: &Palette, icon: Icon, tooltip: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(9), p.surface_hover);
    }
    let icon_color = if response.hovered() {
        p.text
    } else {
        p.text_muted
    };
    paint_icon(
        ui.painter(),
        icon,
        egui::Rect::from_center_size(rect.center(), Vec2::splat(17.0)),
        icon_color,
    );
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn text_input(
    ui: &mut Ui,
    p: &Palette,
    value: &mut String,
    hint: &str,
    width: f32,
) -> Response {
    text_input_ex(ui, p, value, hint, width, false)
}

pub fn password_input(
    ui: &mut Ui,
    p: &Palette,
    value: &mut String,
    hint: &str,
    width: f32,
) -> Response {
    text_input_ex(ui, p, value, hint, width, true)
}

fn text_input_ex(
    ui: &mut Ui,
    p: &Palette,
    value: &mut String,
    hint: &str,
    width: f32,
    password: bool,
) -> Response {
    let outer_width = if width.is_finite() {
        width
    } else {
        ui.available_width()
    };
    let response = Frame::new()
        .fill(p.input_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width((outer_width - 24.0).max(40.0));
            ui.add(
                TextEdit::singleline(value)
                    .frame(false)
                    .hint_text(
                        RichText::new(hint)
                            .color(p.text_faint)
                            .font(theme::regular(13.5)),
                    )
                    .font(theme::regular(13.5))
                    .text_color(p.text)
                    .password(password)
                    .desired_width(f32::INFINITY),
            )
        })
        .inner;
    response
}

pub fn toggle_switch(ui: &mut Ui, p: &Palette, on: &mut bool, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(42.0, 24.0), sense);
    let t = ui.ctx().animate_bool(response.id, *on);
    let off_fill = p.surface_active;
    let on_fill = p.orange;
    let fill = lerp_color(off_fill, on_fill, if enabled { t } else { 0.0 });
    ui.painter().rect_filled(rect, CornerRadius::same(12), fill);
    let center_x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), t);
    ui.painter().circle_filled(
        egui::pos2(center_x, rect.center().y),
        8.2,
        if enabled {
            Color32::from_rgb(255, 250, 245)
        } else {
            p.text_faint
        },
    );
    if enabled && response.clicked() {
        *on = !*on;
        ui.ctx().request_repaint();
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn segmented(
    ui: &mut Ui,
    p: &Palette,
    options: &[&str],
    selected: &mut usize,
    enabled: bool,
) -> bool {
    let width = ui.available_width();
    let height = 36.0;
    let (rect, track) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let outer = CornerRadius::same(10);
    ui.painter().rect_filled(rect, outer, p.surface_alt);
    ui.painter().rect_stroke(
        rect,
        outer,
        Stroke::new(1.0_f32, p.border),
        StrokeKind::Inside,
    );
    let count = options.len().max(1) as f32;
    let gap = 3.0;
    let cell_width = (rect.width() - gap * 2.0) / count;
    let mut changed = false;
    for (index, option) in options.iter().enumerate() {
        let cell = egui::Rect::from_min_size(
            egui::pos2(
                rect.left() + gap + index as f32 * cell_width,
                rect.top() + gap,
            ),
            Vec2::new(cell_width, rect.height() - gap * 2.0),
        );
        let response = ui.interact(
            cell,
            track.id.with(index),
            if enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let is_selected = *selected == index;
        if is_selected {
            ui.painter()
                .rect_filled(cell, CornerRadius::same(8), p.surface_hover);
            ui.painter().rect_stroke(
                cell,
                CornerRadius::same(8),
                Stroke::new(1.0_f32, p.border_strong),
                StrokeKind::Inside,
            );
        }
        let color = if !enabled {
            p.text_faint
        } else if is_selected {
            p.text
        } else if response.hovered() {
            p.text
        } else {
            p.text_muted
        };
        let font = if is_selected {
            theme::medium(13.0)
        } else {
            theme::regular(13.0)
        };
        ui.painter()
            .text(cell.center(), Align2::CENTER_CENTER, *option, font, color);
        if enabled && response.clicked() && *selected != index {
            *selected = index;
            changed = true;
        }
    }
    changed
}

pub fn progress_bar(
    ui: &mut Ui,
    p: &Palette,
    fraction: f32,
    height: f32,
    color: Color32,
) -> Response {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let radius = CornerRadius::same((height / 2.0).round().clamp(2.0, 200.0) as u8);
    ui.painter().rect_filled(rect, radius, p.surface_active);
    let fraction = fraction.clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * fraction).max(height).min(rect.width()));
        ui.painter().rect_filled(fill, radius, color);
    }
    response
}

pub fn badge(ui: &mut Ui, _p: &Palette, text: &str, color: Color32, soft: Color32) -> Response {
    Frame::new()
        .fill(soft)
        .corner_radius(CornerRadius::same(20))
        .inner_margin(Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(theme::medium(11.5)).color(color));
        })
        .response
}

pub fn divider(ui: &mut Ui, p: &Palette) {
    ui.add_space(3.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
    ui.add_space(3.0);
}

pub fn soft_icon_tile(
    ui: &mut Ui,
    p: &Palette,
    icon: Icon,
    color: Color32,
    soft: Color32,
    size: f32,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same((size * 0.28) as u8), soft);
    paint_icon(
        ui.painter(),
        icon,
        egui::Rect::from_center_size(rect.center(), Vec2::splat(size * 0.5)),
        color,
    );
    let _ = p;
    response
}

pub fn empty_state(ui: &mut Ui, p: &Palette, icon: Icon, title: &str, message: &str) {
    ui.vertical_centered(|ui| {
        ui.add_space(12.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(52.0), Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 26.0, p.orange_soft);
        paint_icon(
            ui.painter(),
            icon,
            egui::Rect::from_center_size(rect.center(), Vec2::splat(24.0)),
            p.orange,
        );
        ui.add_space(10.0);
        ui.label(
            RichText::new(title)
                .font(theme::semibold(15.0))
                .color(p.text),
        );
        ui.add(
            egui::Label::new(
                RichText::new(message)
                    .font(theme::regular(12.5))
                    .color(p.text_muted),
            )
            .wrap(),
        );
        ui.add_space(8.0);
    });
}

pub fn setting_label(ui: &mut Ui, p: &Palette, title: &str, hint: &str) {
    ui.label(RichText::new(title).font(theme::medium(13.5)).color(p.text));
    if !hint.is_empty() {
        ui.add(
            egui::Label::new(
                RichText::new(hint)
                    .font(theme::regular(12.0))
                    .color(p.text_muted),
            )
            .wrap(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Context, Event, Modifiers, PointerButton, Pos2, RawInput, Rect};

    /// Two switches with the same number of options, in sibling cards, once
    /// shared an ID, so the lower one took the clicks meant for the upper one.
    #[test]
    fn switches_in_sibling_cards_keep_their_own_clicks() {
        let ctx = Context::default();
        crate::theme::install_fonts(&ctx);
        let palette = Palette::for_theme(
            backitup_core::ThemePreference::Dark,
            backitup_core::WindowMaterial::Solid,
        );
        let mut selected = [0usize; 2];
        let mut first = Pos2::ZERO;
        let mut frame = |events: Vec<Event>, first: &mut Pos2| {
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 400.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                eframe::egui::CentralPanel::default().show(ctx, |ui| {
                    for (card, value) in selected.iter_mut().enumerate() {
                        eframe::egui::Frame::new().show(ui, |ui| {
                            if card == 0 {
                                let next = ui.cursor().min;
                                *first = next + Vec2::new(ui.available_width() * 0.75, 18.0);
                            }
                            segmented(ui, &palette, &["One", "Two"], value, true);
                        });
                    }
                });
            });
            selected
        };
        frame(vec![], &mut first);
        let pos = first;
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![Event::PointerMoved(pos)], &mut first);
        frame(vec![button(true)], &mut first);
        assert_eq!(frame(vec![button(false)], &mut first), [1, 0]);
    }
}

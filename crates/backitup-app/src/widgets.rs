//! The controls every page is built from. docs/DESIGN.md is the rule book.

use crate::icons::{paint_icon, Icon};
use crate::theme::{self, Palette};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, CursorIcon, Frame, Layout, Margin, Rect, Response,
    RichText, Sense, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, Vec2,
};

pub const CONTROL: f32 = 32.0;
pub const HOVER_TIME: f32 = 0.14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Quiet,
    Danger,
}

pub fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    // `Color32` channels are already premultiplied by alpha.
    Color32::from_rgba_premultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

fn radius() -> CornerRadius {
    CornerRadius::same(6)
}

fn button_colors(p: &Palette, kind: ButtonKind, hover: f32) -> (Color32, Color32, Color32) {
    let none = Color32::TRANSPARENT;
    match kind {
        ButtonKind::Primary => (
            lerp_color(p.accent, p.accent_hover, hover),
            p.on_accent,
            none,
        ),
        ButtonKind::Secondary => (
            lerp_color(p.surface, p.surface_hover, hover),
            p.text,
            lerp_color(p.border, p.border_strong, hover),
        ),
        ButtonKind::Quiet => (
            lerp_color(none, p.surface_hover, hover),
            lerp_color(p.text_muted, p.text, hover),
            none,
        ),
        ButtonKind::Danger => (
            lerp_color(p.danger_soft, theme::tint(p.danger, 46), hover),
            p.danger,
            theme::tint(p.danger, 80),
        ),
    }
}

/// How wide `button` will be, so a text field can take the rest of a row.
pub fn button_width(ui: &Ui, label: &str, icon: Option<Icon>) -> f32 {
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::medium(13.0), Color32::WHITE)
        .size()
        .x;
    (text + if icon.is_some() { 24.0 } else { 0.0 } + 24.0).ceil()
}

/// Icon and label are centred together.
pub fn button(
    ui: &mut Ui,
    p: &Palette,
    label: &str,
    icon: Option<Icon>,
    kind: ButtonKind,
    enabled: bool,
) -> Response {
    let width = button_width(ui, label, icon);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, CONTROL), sense);
    let hover = ui.ctx().animate_bool_with_time(
        response.id.with("hover"),
        enabled && response.hovered(),
        HOVER_TIME,
    );
    let (mut fill, mut color, border) = button_colors(p, kind, hover);
    if !enabled {
        color = p.text_faint;
        if kind == ButtonKind::Primary {
            fill = p.surface_active;
        }
    }
    let painter = ui.painter();
    painter.rect_filled(rect, radius(), fill);
    painter.rect_stroke(
        rect,
        radius(),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    let galley = painter.layout_no_wrap(label.to_owned(), theme::medium(13.0), color);
    let icon_space = if icon.is_some() { 24.0 } else { 0.0 };
    let left = rect.center().x - (galley.size().x + icon_space) / 2.0;
    if let Some(icon) = icon {
        let at = Rect::from_center_size(egui::pos2(left + 8.0, rect.center().y), Vec2::splat(16.0));
        paint_icon(painter, icon, at, color);
    }
    let at = egui::pos2(left + icon_space, rect.center().y - galley.size().y / 2.0);
    painter.galley(at, galley, color);
    if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    }
}

pub fn icon_button(ui: &mut Ui, p: &Palette, icon: Icon, tooltip: &str, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(CONTROL), sense);
    let hover = ui.ctx().animate_bool_with_time(
        response.id.with("hover"),
        enabled && response.hovered(),
        HOVER_TIME,
    );
    ui.painter().rect_filled(
        rect,
        radius(),
        lerp_color(Color32::TRANSPARENT, p.surface_hover, hover),
    );
    paint_icon(
        ui.painter(),
        icon,
        Rect::from_center_size(rect.center(), Vec2::splat(16.0)),
        lerp_color(p.text_muted, p.text, hover),
    );
    response
        .on_hover_text(tooltip)
        .on_hover_cursor(CursorIcon::PointingHand)
}

pub fn text_input(
    ui: &mut Ui,
    p: &Palette,
    value: &mut String,
    hint: &str,
    width: f32,
    password: bool,
) -> Response {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width.max(48.0), CONTROL), Sense::hover());
    ui.painter().rect_filled(rect, radius(), p.input_bg);
    let mut inner = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(10.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    let response = inner.add(
        TextEdit::singleline(value)
            .frame(false)
            .margin(Margin::ZERO)
            .hint_text(
                RichText::new(hint)
                    .color(p.text_faint)
                    .font(theme::regular(13.0)),
            )
            .font(theme::regular(13.0))
            .text_color(p.text)
            .password(password)
            .desired_width(rect.width() - 20.0),
    );
    let border = if response.has_focus() {
        p.accent
    } else {
        p.border
    };
    ui.painter().rect_stroke(
        rect,
        radius(),
        Stroke::new(1.0_f32, border),
        StrokeKind::Inside,
    );
    response
}

/// A field with its button to the right; together they fill the row.
pub fn input_with_button(
    ui: &mut Ui,
    p: &Palette,
    value: &mut String,
    hint: &str,
    label: &str,
    icon: Icon,
    enabled: bool,
) -> (Response, bool) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let width = ui.available_width() - button_width(ui, label, Some(icon)) - 8.0;
        let field = text_input(ui, p, value, hint, width, false);
        let clicked = button(ui, p, label, Some(icon), ButtonKind::Secondary, enabled).clicked();
        (field, clicked)
    })
    .inner
}

/// A list to pick one thing from, as tall as the other controls.
pub fn drop_down(
    ui: &mut Ui,
    id: impl std::hash::Hash,
    width: f32,
    shown: &str,
    add: impl FnOnce(&mut Ui),
) {
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = CONTROL;
        egui::ComboBox::from_id_salt(id)
            .width(width)
            .height(280.0)
            .truncate()
            .selected_text(RichText::new(shown).font(theme::regular(12.5)))
            .show_ui(ui, add);
    });
}

pub fn toggle_switch(ui: &mut Ui, p: &Palette, on: &mut bool, enabled: bool) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(40.0, 22.0), sense);
    if enabled && response.clicked() {
        *on = !*on;
        response.mark_changed();
        ui.ctx().request_repaint();
    }
    let t = ui.ctx().animate_bool_with_time(response.id, *on, 0.16);
    let fill = lerp_color(p.surface_active, p.accent, if enabled { t } else { 0.0 });
    ui.painter().rect_filled(rect, CornerRadius::same(11), fill);
    let x = egui::lerp((rect.left() + 11.0)..=(rect.right() - 11.0), t);
    ui.painter().circle_filled(
        egui::pos2(x, rect.center().y),
        8.2,
        if enabled {
            lerp_color(p.text_muted, p.on_accent, t)
        } else {
            p.text_faint
        },
    );
    if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    }
}

/// Fills the width it is given. The marker slides to the chosen option.
pub fn segmented(
    ui: &mut Ui,
    p: &Palette,
    options: &[&str],
    selected: &mut usize,
    enabled: bool,
) -> bool {
    let width = ui.available_width();
    let (rect, track) = ui.allocate_exact_size(Vec2::new(width, CONTROL), Sense::hover());
    ui.painter().rect_filled(rect, radius(), p.input_bg);
    ui.painter().rect_stroke(
        rect,
        radius(),
        Stroke::new(1.0_f32, p.border),
        StrokeKind::Inside,
    );
    let inner = rect.shrink(3.0);
    let cell_width = inner.width() / options.len().max(1) as f32;
    let cell = |index: f32| {
        Rect::from_min_size(
            egui::pos2(inner.left() + index * cell_width, inner.top()),
            Vec2::new(cell_width, inner.height()),
        )
    };
    let mut changed = false;
    let responses: Vec<Response> = (0..options.len())
        .map(|index| {
            let sense = if enabled {
                Sense::click()
            } else {
                Sense::hover()
            };
            ui.interact(cell(index as f32), track.id.with(index), sense)
        })
        .collect();
    for (index, response) in responses.iter().enumerate() {
        if enabled && response.clicked() && *selected != index {
            *selected = index;
            changed = true;
        }
    }
    let at = ui
        .ctx()
        .animate_value_with_time(track.id.with("marker"), *selected as f32, 0.16);
    if *selected < options.len() {
        ui.painter()
            .rect_filled(cell(at), CornerRadius::same(4), p.surface_active);
    }
    for (index, (option, response)) in options.iter().zip(responses).enumerate() {
        let chosen = *selected == index;
        let color = if !enabled {
            p.text_faint
        } else if chosen || response.hovered() {
            p.text
        } else {
            p.text_muted
        };
        ui.painter().text(
            cell(index as f32).center(),
            Align2::CENTER_CENTER,
            *option,
            theme::medium(12.5),
            color,
        );
        if enabled {
            response.on_hover_cursor(CursorIcon::PointingHand);
        }
    }
    changed
}

pub fn progress_bar(ui: &mut Ui, p: &Palette, fraction: Option<f32>, color: Color32) {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
    let round = CornerRadius::same(2);
    ui.painter().rect_filled(rect, round, p.surface_active);
    let part = match fraction {
        Some(fraction) => {
            let shown =
                ui.ctx()
                    .animate_value_with_time(response.id, fraction.clamp(0.0, 1.0), 0.18);
            Rect::from_min_size(rect.min, Vec2::new(rect.width() * shown, rect.height()))
        }
        // Length unknown: a short bar that travels while work goes on.
        None => {
            let time = ui.input(|input| input.time);
            let start = ((time / 1.4).fract() as f32) * 1.3 - 0.3;
            let left = rect.left() + rect.width() * start;
            ui.ctx().request_repaint();
            Rect::from_min_max(
                egui::pos2(left, rect.top()),
                egui::pos2(left + rect.width() * 0.3, rect.bottom()),
            )
            .intersect(rect)
        }
    };
    ui.painter().rect_filled(part, round, color);
}

fn line(ui: &mut Ui, p: &Palette) {
    ui.add_space(12.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::ZERO, p.border);
    ui.add_space(12.0);
}

/// The inside of a card: rows with a line between them.
pub struct Card<'a> {
    p: &'a Palette,
    empty: bool,
}

impl Card<'_> {
    fn next(&mut self, ui: &mut Ui) {
        if !self.empty {
            line(ui, self.p);
        }
        self.empty = false;
    }

    /// Anything that fills the card's width.
    pub fn block<R>(&mut self, ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
        self.next(ui);
        add(ui)
    }

    /// Something that belongs to the row above, so no line parts them. It
    /// starts where that row's text does.
    pub fn more(&mut self, ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.vertical(add);
        });
    }

    /// A name and hint with a control under them.
    pub fn field<R>(
        &mut self,
        ui: &mut Ui,
        label: &str,
        hint: &str,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        let p = self.p;
        self.block(ui, |ui| {
            ui.label(RichText::new(label).font(theme::medium(13.0)).color(p.text));
            ui.add_space(2.0);
            ui.label(
                RichText::new(hint)
                    .font(theme::regular(12.0))
                    .color(p.text_muted),
            );
            ui.add_space(8.0);
            add(ui)
        })
    }

    /// A name and hint on the left, a control on the right.
    pub fn row<R>(
        &mut self,
        ui: &mut Ui,
        title: &str,
        hint: &str,
        control_width: f32,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        self.next(ui);
        entry(
            ui,
            self.p,
            None,
            title,
            hint,
            self.p.text_muted,
            control_width,
            add,
        )
    }

    /// Like `row`, with an icon in front and one line per text.
    #[allow(clippy::too_many_arguments)]
    pub fn item<R>(
        &mut self,
        ui: &mut Ui,
        icon: (Icon, Color32),
        title: &str,
        detail: &str,
        detail_color: Color32,
        control_width: f32,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> R {
        self.next(ui);
        entry(
            ui,
            self.p,
            Some(icon),
            title,
            detail,
            detail_color,
            control_width,
            add,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn entry<R>(
    ui: &mut Ui,
    p: &Palette,
    icon: Option<(Icon, Color32)>,
    title: &str,
    hint: &str,
    hint_color: Color32,
    control_width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let width = ui.available_width();
    let indent = if icon.is_some() { 28.0 } else { 0.0 };
    let text_width = (width - indent - control_width - 16.0).max(80.0);
    let layout = |ui: &Ui, text: &str, font, color| {
        let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, text_width);
        // List entries stay one line each; settings may wrap their hint.
        if icon.is_some() {
            job.wrap.max_rows = 1;
            job.wrap.break_anywhere = true;
        }
        ui.painter().layout_job(job)
    };
    let title = layout(ui, title, theme::medium(13.0), p.text);
    let hint = (!hint.is_empty()).then(|| layout(ui, hint, theme::regular(12.0), hint_color));
    let text_height = title.size().y + hint.as_ref().map_or(0.0, |h| h.size().y + 2.0);
    let height = text_height.max(CONTROL);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let top = rect.center().y - text_height / 2.0;
    let left = rect.left() + indent;
    if let Some((icon, color)) = icon {
        let at = Rect::from_center_size(
            egui::pos2(rect.left() + 8.0, rect.center().y),
            Vec2::splat(16.0),
        );
        paint_icon(ui.painter(), icon, at, color);
    }
    let title_height = title.size().y;
    ui.painter().galley(egui::pos2(left, top), title, p.text);
    if let Some(hint) = hint {
        ui.painter()
            .galley(egui::pos2(left, top + title_height + 2.0), hint, hint_color);
    }
    let mut control = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_max(
                egui::pos2(rect.right() - control_width, rect.top()),
                rect.max,
            ))
            .layout(Layout::right_to_left(Align::Center)),
    );
    control.spacing_mut().item_spacing.x = 8.0;
    add(&mut control)
}

/// A tick box. `label` names it for screen readers.
pub fn check_box(ui: &mut Ui, p: &Palette, on: &mut bool, label: &str) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
        ui.ctx().request_repaint();
    }
    let edge = if *on || response.hovered() {
        p.accent
    } else {
        p.border_strong
    };
    let fill = if *on { p.accent } else { Color32::TRANSPARENT };
    ui.painter().rect(
        rect,
        CornerRadius::same(4),
        fill,
        Stroke::new(1.5_f32, edge),
        StrokeKind::Inside,
    );
    if *on {
        paint_icon(ui.painter(), Icon::Check, rect.shrink(2.0), p.on_accent);
    }
    let checked = *on;
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, checked, label)
    });
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn card_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
}

/// The rows of a bar fixed under a page: a card's insides without its box.
pub fn footer(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui, &mut Card)) {
    Frame::new().inner_margin(Margin::same(16)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui, &mut Card { p, empty: true });
    });
}

pub fn card(ui: &mut Ui, p: &Palette, add: impl FnOnce(&mut Ui, &mut Card)) {
    card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add(ui, &mut Card { p, empty: true });
    });
}

/// A small heading above a card. An empty title gives the card alone.
pub fn section(ui: &mut Ui, p: &Palette, title: &str, add: impl FnOnce(&mut Ui, &mut Card)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if !title.is_empty() {
            ui.label(
                RichText::new(title)
                    .font(theme::semibold(13.0))
                    .color(p.text_muted),
            );
            ui.add_space(8.0);
        }
        card(ui, p, add);
        ui.add_space(16.0);
    });
}

/// Page title, with its actions on the right.
pub fn page_header(ui: &mut Ui, p: &Palette, title: &str, actions: impl FnOnce(&mut Ui)) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), CONTROL), Sense::hover());
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        title,
        theme::semibold(20.0),
        p.text,
    );
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::right_to_left(Align::Center)),
    );
    right.spacing_mut().item_spacing.x = 8.0;
    actions(&mut right);
    ui.add_space(8.0);
}

pub fn empty_state(ui: &mut Ui, icon: Icon, p: &Palette, title: &str, message: &str) {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.add_space(24.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
        paint_icon(ui.painter(), icon, rect, p.text_faint);
        ui.add_space(8.0);
        ui.label(RichText::new(title).font(theme::medium(14.0)).color(p.text));
        ui.label(
            RichText::new(message)
                .font(theme::regular(12.0))
                .color(p.text_muted),
        );
        ui.add_space(24.0);
    });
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
        let palette = Palette::for_theme(backitup_core::ThemePreference::Dark, None, None);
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

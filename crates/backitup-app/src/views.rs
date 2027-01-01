//! Everything on screen: the window frame and the seven pages.
//! docs/DESIGN.md says where each control belongs and how it looks.

use super::exclusions;
use super::probe::{PathState, Probe};
use super::*;
use crate::widgets::{
    button, button_width, icon_button, input_with_button, lerp_color, page_header, progress_bar,
    section, segmented, text_input, toggle_switch, ButtonKind, Card, CONTROL,
};
use eframe::egui::UiBuilder;

const RAIL: f32 = 56.0;
const SIDEBAR: f32 = 208.0;
const TITLEBAR: f32 = 40.0;
const COLUMN: f32 = 780.0;
const PAD: f32 = 24.0;

const LOCAL: &str = "local-folder";
const DRIVE: &str = "google-drive";
const ONEDRIVE: &str = "onedrive";

const SIZE_TAB: usize = 2;

pub(super) fn plural(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

pub(super) fn connector_name(id: &str) -> &'static str {
    match id {
        LOCAL => "the folder",
        DRIVE => "Google Drive",
        ONEDRIVE => "OneDrive",
        _ => "the destination",
    }
}

fn file_name_of(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

impl BackitupApp {
    /// The whole window: title bar, sidebar and the page sheet.
    pub(super) fn window(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        let full = ui.max_rect();
        // Nothing to lay out while minimized.
        if full.width() < 400.0 || full.height() < 300.0 {
            return;
        }
        let mut bar = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_size(
            full.min,
            Vec2::new(full.width(), TITLEBAR),
        )));
        self.titlebar(&mut bar, p, ctx);

        let open = ctx.animate_bool_with_time(
            Id::new("backitup-sidebar-width"),
            !self.sidebar_collapsed,
            0.18,
        );
        let side = egui::lerp(RAIL..=SIDEBAR, open);
        let below = full.top() + TITLEBAR;
        self.sidebar(
            ui,
            p,
            Rect::from_min_max(
                egui::pos2(full.left(), below),
                egui::pos2(full.left() + side, full.bottom()),
            ),
            open,
        );

        let sheet = Rect::from_min_max(egui::pos2(full.left() + side, below), full.max);
        let corner = CornerRadius {
            nw: 8,
            ne: 0,
            sw: 0,
            se: 0,
        };
        ui.painter().rect_filled(sheet, corner, p.panel);
        // The outline runs past the right and bottom edges, so only the top and
        // left of it show.
        ui.painter().rect_stroke(
            Rect::from_min_max(sheet.min, sheet.max + Vec2::splat(2.0)),
            corner,
            Stroke::new(1.0_f32, p.border),
            egui::StrokeKind::Inside,
        );

        let now = ctx.input(|input| input.time);
        if self.shown_page != self.page {
            self.shown_page = self.page;
            self.shown_at = now;
        }
        let shown = (((now - self.shown_at) / 0.18).clamp(0.0, 1.0)) as f32;
        let eased = 1.0 - (1.0 - shown) * (1.0 - shown);
        if shown < 1.0 {
            ctx.request_repaint();
        }

        let mut body = ui.new_child(
            UiBuilder::new()
                .max_rect(sheet.shrink(1.0))
                .layout(Layout::top_down(Align::Min)),
        );
        body.set_clip_rect(sheet.shrink(1.0));
        // A page with a bar under it scrolls in what is left above.
        let mut room_below = 0.0;
        if self.has_restore_bar() {
            room_below = self.restore_bar_height();
            let bar = sheet.shrink(1.0);
            // The files stop at this line; they do not slide under the bar.
            ui.painter().hline(
                bar.x_range(),
                bar.bottom() - room_below,
                Stroke::new(1.0_f32, p.border),
            );
            // The scroll area lets drawing spill a few points past itself.
            let mut clip = body.clip_rect();
            clip.max.y = bar.bottom() - room_below - 0.5;
            body.set_clip_rect(clip);
            let width = (bar.width() - PAD * 2.0).min(COLUMN);
            let left = bar.left() + ((bar.width() - width) / 2.0).floor();
            let mut under = ui.new_child(
                UiBuilder::new()
                    .max_rect(Rect::from_min_size(
                        egui::pos2(left, bar.bottom() - room_below),
                        Vec2::new(width, room_below),
                    ))
                    .layout(Layout::top_down(Align::Min)),
            );
            self.restore_bar(&mut under, p);
        }
        ScrollArea::vertical()
            .id_salt(("backitup-scroll", self.page as u8))
            .auto_shrink([false, false])
            .max_height((sheet.height() - 2.0 - room_below).max(0.0))
            .show(&mut body, |ui| {
                ui.visuals_mut().widgets.inactive.bg_fill = p.border_strong;
                ui.visuals_mut().widgets.hovered.bg_fill = p.text_muted;
                let room = ui.available_width();
                let width = (room - PAD * 2.0).min(COLUMN);
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.add_space(((room - width) / 2.0).floor());
                    ui.vertical(|ui| {
                        // The zero above only centres the column; don't pass it on.
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.set_width(width);
                        ui.add_space(PAD + (1.0 - eased) * 8.0);
                        ui.multiply_opacity(eased.max(0.05));
                        self.sign_in_notice(ui, p);
                        match self.page {
                            Page::Home => self.page_home(ui, p),
                            Page::Files => self.page_files(ui, p),
                            Page::Backup => self.page_backup(ui, p),
                            Page::Destinations => self.page_destinations(ui, p),
                            Page::Restore => self.page_restore(ui, p),
                            Page::Tools => self.page_tools(ui, p, ctx),
                            Page::History => self.page_history(ui, p),
                            Page::Settings => self.page_settings(ui, p, ctx),
                        }
                        ui.add_space(8.0);
                    });
                });
            });
    }

    /// F12: egui's inspector. Changes made here last until the app closes.
    #[cfg(debug_assertions)]
    pub(super) fn devtools(&mut self, ctx: &Context) {
        if ctx.input(|input| input.key_pressed(egui::Key::F12)) {
            self.devtools_open = !self.devtools_open;
        }
        egui::Window::new("Developer tools (F12)")
            .open(&mut self.devtools_open)
            .vscroll(true)
            .default_width(360.0)
            .show(ctx, |ui| {
                egui::CollapsingHeader::new("Style, spacing and colours")
                    .show(ui, |ui| ctx.settings_ui(ui));
                egui::CollapsingHeader::new("Inspection").show(ui, |ui| ctx.inspection_ui(ui));
                egui::CollapsingHeader::new("Memory").show(ui, |ui| ctx.memory_ui(ui));
            });
    }

    pub(super) fn handle_window_edges(&self, ctx: &Context) {
        use egui::viewport::ResizeDirection as Direction;
        let Some(pointer) = ctx.input(|input| input.pointer.hover_pos()) else {
            return;
        };
        let rect = ctx.content_rect();
        let edge = 5.0;
        let left = pointer.x <= rect.left() + edge;
        let right = pointer.x >= rect.right() - edge;
        let top = pointer.y <= rect.top() + edge;
        let bottom = pointer.y >= rect.bottom() - edge;
        let (direction, cursor) = match (left, right, top, bottom) {
            (true, _, true, _) => (Direction::NorthWest, CursorIcon::ResizeNwSe),
            (_, true, true, _) => (Direction::NorthEast, CursorIcon::ResizeNeSw),
            (true, _, _, true) => (Direction::SouthWest, CursorIcon::ResizeNeSw),
            (_, true, _, true) => (Direction::SouthEast, CursorIcon::ResizeNwSe),
            (true, ..) => (Direction::West, CursorIcon::ResizeHorizontal),
            (_, true, ..) => (Direction::East, CursorIcon::ResizeHorizontal),
            (_, _, true, _) => (Direction::North, CursorIcon::ResizeVertical),
            (_, _, _, true) => (Direction::South, CursorIcon::ResizeVertical),
            _ => return,
        };
        ctx.set_cursor_icon(cursor);
        if ctx.input(|input| input.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }

    fn titlebar(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        let rect = ui.max_rect();
        let drag = ui.interact(rect, Id::new("backitup-title"), Sense::click_and_drag());
        let painter = ui.painter().clone();
        let y = rect.center().y;

        // Lines up with the icons in the sidebar.
        let toggle = Rect::from_center_size(
            egui::pos2(rect.left() + RAIL / 2.0, y),
            Vec2::new(40.0, CONTROL),
        );
        let toggle_response =
            ui.interact(toggle, Id::new("backitup-title-sidebar"), Sense::click());
        if toggle_response.hovered() {
            painter.rect_filled(toggle, CornerRadius::same(6), p.surface_hover);
        }
        paint_icon(
            &painter,
            Icon::Sidebar,
            Rect::from_center_size(toggle.center(), Vec2::splat(16.0)),
            p.text_muted,
        );
        if toggle_response.clicked() {
            self.sidebar_collapsed = !self.sidebar_collapsed;
        }
        let logo = Rect::from_min_size(egui::pos2(rect.left() + RAIL, y - 8.0), Vec2::splat(16.0));
        painter.image(
            self.logo.id(),
            logo,
            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        painter.text(
            egui::pos2(logo.right() + 8.0, y),
            Align2::LEFT_CENTER,
            "BackItUp",
            theme::medium(12.5),
            p.text,
        );

        let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
        let caption = |ui: &mut Ui, index: f32, name: &str, hover_fill: Color32| {
            caption_button(ui, rect, index, name, hover_fill)
        };
        let (at, close) = caption(ui, 0.0, "close", Color32::from_rgb(196, 43, 28));
        let color = if close.hovered() {
            Color32::WHITE
        } else {
            p.text_muted
        };
        paint_icon(
            &painter,
            Icon::X,
            Rect::from_center_size(at, Vec2::splat(15.0)),
            color,
        );
        let (at, maximize) = caption(ui, 1.0, "maximize", p.surface_hover);
        let line = Stroke::new(1.0_f32, p.text_muted);
        let outline = |center: egui::Pos2, size: f32| {
            painter.rect_stroke(
                Rect::from_center_size(center, Vec2::splat(size)),
                CornerRadius::same(1),
                line,
                egui::StrokeKind::Inside,
            );
        };
        if maximized {
            outline(at + Vec2::new(-1.0, 1.0), 8.0);
            painter.line_segment(
                [at + Vec2::new(-1.0, -5.0), at + Vec2::new(5.0, -5.0)],
                line,
            );
            painter.line_segment([at + Vec2::new(5.0, -5.0), at + Vec2::new(5.0, 1.0)], line);
        } else {
            outline(at, 10.0);
        }
        let (at, minimize) = caption(ui, 2.0, "minimize", p.surface_hover);
        painter.line_segment([at + Vec2::new(-5.0, 0.0), at + Vec2::new(5.0, 0.0)], line);

        if close.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        } else if maximize.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        } else if minimize.clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
        } else if drag.drag_started_by(PointerButton::Primary) {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        } else if drag.double_clicked() {
            ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
        }
    }

    /// Collapses to a rail of icons. The icons do not move while it does.
    fn sidebar(&mut self, ui: &mut Ui, p: &Palette, area: Rect, open: f32) {
        let items = [
            Page::Home,
            Page::Files,
            Page::Backup,
            Page::Destinations,
            Page::Restore,
            Page::Tools,
            Page::History,
        ];
        let slot = |top: f32| {
            Rect::from_min_size(
                egui::pos2(area.left() + 8.0, top),
                Vec2::new(area.width() - 16.0, CONTROL),
            )
        };
        for (index, page) in items.into_iter().enumerate() {
            self.sidebar_item(
                ui,
                p,
                slot(area.top() + 4.0 + index as f32 * 36.0),
                page,
                open,
            );
        }
        self.sidebar_item(
            ui,
            p,
            slot(area.bottom() - 8.0 - CONTROL),
            Page::Settings,
            open,
        );
        let mut above = area.bottom() - 8.0 - 2.0 * CONTROL - 8.0;
        if !self.snapshot.config.general.hide_guide_button {
            self.guide_button(ui, p, slot(above), open);
            above -= CONTROL + 8.0;
        }
        if self.update_available() {
            let rect = slot(above);
            self.update_pill(ui, p, rect, open);
        }
    }

    /// Replays the first-run guide.
    fn guide_button(&mut self, ui: &mut Ui, p: &Palette, rect: Rect, open: f32) {
        let response = ui
            .interact(rect, Id::new("backitup-guide-button"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let hover = ui
            .ctx()
            .animate_bool_with_time(response.id, response.hovered(), 0.14);
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(6),
            lerp_color(Color32::TRANSPARENT, p.surface_hover, hover),
        );
        paint_icon(
            ui.painter(),
            Icon::Info,
            Rect::from_center_size(
                egui::pos2(rect.left() + 20.0, rect.center().y),
                Vec2::splat(16.0),
            ),
            p.text_muted,
        );
        if open > 0.0 {
            let mut painter = ui.painter().with_clip_rect(rect);
            painter.multiply_opacity(open);
            painter.text(
                egui::pos2(rect.left() + 40.0, rect.center().y),
                Align2::LEFT_CENTER,
                "How to use",
                theme::medium(13.0),
                p.text_muted,
            );
        }
        if response.clicked() {
            self.start_guide();
        }
        if open < 0.5 {
            response.on_hover_text("How to use");
        }
    }

    /// A filled button above Settings while an update waits.

    fn update_pill(&mut self, ui: &mut Ui, p: &Palette, rect: Rect, open: f32) {
        let response = ui
            .interact(rect, Id::new("backitup-update"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let hover = ui
            .ctx()
            .animate_bool_with_time(response.id, response.hovered(), 0.14);
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(6),
            lerp_color(p.accent, p.text, hover * 0.12),
        );
        paint_icon(
            ui.painter(),
            Icon::Download,
            Rect::from_center_size(
                egui::pos2(rect.left() + 20.0, rect.center().y),
                Vec2::splat(16.0),
            ),
            p.on_accent,
        );
        if open > 0.0 {
            let mut painter = ui.painter().with_clip_rect(rect);
            painter.multiply_opacity(open);
            painter.text(
                egui::pos2(rect.left() + 40.0, rect.center().y),
                Align2::LEFT_CENTER,
                "Update now",
                theme::medium(13.0),
                p.on_accent,
            );
        }
        if response.clicked() {
            self.start_update(ui.ctx());
        }
        if open < 0.5 {
            response.on_hover_text("Update now");
        }
    }

    fn sidebar_item(&mut self, ui: &mut Ui, p: &Palette, rect: Rect, page: Page, open: f32) {
        let response = ui
            .interact(rect, Id::new(("backitup-nav", page as u8)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let selected = self.page == page;
        let hover =
            ui.ctx()
                .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.14);
        let chosen = ui
            .ctx()
            .animate_bool_with_time(response.id.with("chosen"), selected, 0.16);
        ui.painter().rect_filled(
            rect,
            CornerRadius::same(6),
            lerp_color(Color32::TRANSPARENT, p.surface_hover, hover.max(chosen)),
        );
        if chosen > 0.0 {
            ui.painter().rect_filled(
                Rect::from_center_size(
                    egui::pos2(rect.left() + 1.5, rect.center().y),
                    Vec2::new(3.0, 16.0 * chosen),
                ),
                CornerRadius::same(2),
                p.accent,
            );
        }
        // The guide points at the screen it is talking about.
        if self
            .guide_step
            .is_some_and(|step| guide::STEPS[step].0 == page)
        {
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(6),
                Stroke::new(1.0_f32, p.accent),
                egui::StrokeKind::Inside,
            );
        }
        let color = if selected { p.accent } else { p.text_muted };
        paint_icon(
            ui.painter(),
            page.icon(),
            Rect::from_center_size(
                egui::pos2(rect.left() + 20.0, rect.center().y),
                Vec2::splat(16.0),
            ),
            color,
        );
        if open > 0.0 {
            let mut painter = ui.painter().with_clip_rect(rect);
            painter.multiply_opacity(open);
            painter.text(
                egui::pos2(rect.left() + 40.0, rect.center().y),
                Align2::LEFT_CENTER,
                page.title(),
                theme::medium(13.0),
                if selected { p.text } else { p.text_muted },
            );
        }
        if response.clicked() {
            self.page = page;
            // A scheduled backup may have added to the history since.
            if matches!(page, Page::History | Page::Home) {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
            }
        }
        if open < 0.5 {
            response.on_hover_text(page.title());
        }
    }

    /// Waiting on a connection. It does not block the rest of the app.
    fn sign_in_notice(&mut self, ui: &mut Ui, p: &Palette) {
        let Some(job) = &self.active_job else {
            return;
        };
        let ActiveJobKind::Connect { connector_id } = &job.kind else {
            return;
        };
        const BROWSER: &str = "Finish signing in using your browser.";
        let (title, detail) = match connector_id.as_str() {
            DRIVE => ("Waiting for Google", BROWSER),
            ONEDRIVE => ("Waiting for Microsoft", BROWSER),
            _ => ("Checking the folder", "This takes a moment."),
        };
        section(ui, p, "", |ui, card| {
            card.item(
                ui,
                (Icon::Clock, p.accent),
                title,
                detail,
                p.text_muted,
                0.0,
                |_| {},
            );
        });
    }

    /// Progress for a running or just finished job, in a window of its own so
    /// the main one stays usable. The window never changes size.
    pub(super) fn show_job(&mut self, ctx: &Context, p: &Palette) {
        let running = self.active_job.as_ref().and_then(describe_job);
        let title = match (&running, &self.finished) {
            (Some(job), _) => job.title.clone(),
            (None, Some(finished)) => finished.title.clone(),
            (None, None) => {
                self.job_theme = None;
                return;
            }
        };
        if let Some(job) = &self.active_job {
            self.job_art = match job.kind {
                _ if job.upload.is_some() => JobArt::Upload,
                ActiveJobKind::Upload { .. } => JobArt::Upload,
                ActiveJobKind::Extract => JobArt::Extract,
                ActiveJobKind::Verify => JobArt::App,
                _ => JobArt::Archive,
            };
        }
        if self.job_hidden {
            self.job_theme = None;
            return;
        }
        let size = JOB_SIZE + Vec2::splat(2.0 * JOB_MARGIN as f32) + Vec2::new(0.0, TITLEBAR);
        let mut builder = egui::ViewportBuilder::default()
            .with_title(format!("{title} - BackItUp"))
            .with_inner_size(size)
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_maximize_button(false);
        let (icon, art) = &self.job_icons[self.job_art as usize];
        builder = builder.with_icon(Arc::clone(icon));
        let art = art.id();
        let fill = p.bg;
        self.style_popup(&format!("{title} - BackItUp"));

        let dark = self.applied_theme == ThemePreference::Dark;
        let retheme = self.job_theme != Some(dark);
        self.job_theme = Some(dark);
        let mut actions = JobActions::default();
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("backitup-job"),
            builder,
            |ctx, class| {
                let frame = Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::same(JOB_MARGIN));
                if class == egui::ViewportClass::Embedded {
                    // Only where the platform has no second window.
                    egui::Window::new("job")
                        .title_bar(false)
                        .resizable(false)
                        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                        .frame(frame.stroke(Stroke::new(1.0_f32, p.border_strong)))
                        .show(ctx, |ui| {
                            job_body(ui, p, &running, &self.finished, &mut actions)
                        });
                    return;
                }
                if retheme {
                    let theme = if dark {
                        egui::SystemTheme::Dark
                    } else {
                        egui::SystemTheme::Light
                    };
                    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(theme));
                }
                let mut close = false;
                CentralPanel::default()
                    .frame(Frame::new().fill(fill))
                    .show(ctx, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        close = job_titlebar(ui, p, art);
                        paint_sheet(ui, p);
                        Frame::new()
                            .inner_margin(Margin::same(JOB_MARGIN))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 8.0;
                                job_body(ui, p, &running, &self.finished, &mut actions)
                            });
                    });
                if close || ctx.input(|input| input.viewport().close_requested()) {
                    if running.is_some() {
                        // The job carries on, reached from the tray icon.
                        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                        actions.hide = true;
                    } else {
                        actions.done = true;
                    }
                }
                if running.is_none() && ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
                    actions.done = true;
                }
            },
        );

        if actions.hide {
            if self.tray.is_some() {
                self.job_hidden = true;
                if !self.told_about_hidden_job {
                    self.told_about_hidden_job = true;
                    self.send_notification(
                        "Still working",
                        "Click the tray icon to see the progress.",
                    );
                }
                ctx.request_repaint();
            } else {
                self.toast(ToastKind::Info, "The job is still running.");
            }
        }
        if actions.pause {
            self.toggle_pause();
        }
        if actions.cancel {
            self.cancel_active();
        }
        if let Some(file) = actions.show {
            self.show_reporting(&file);
        }
        if let Some(folder) = actions.open {
            self.open_reporting(&folder);
        }
        if actions.done {
            self.finished = None;
            ctx.request_repaint();
        }
    }

    pub(super) fn show_toasts(&mut self, ctx: &Context, p: &Palette) {
        let now = Instant::now();
        self.toasts
            .retain(|toast| now.duration_since(toast.created).as_secs_f32() < TOAST_SECONDS);
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint();
        egui::Area::new(Id::new("backitup-toasts"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
            .interactable(false)
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                for toast in self.toasts.iter().rev().take(3).rev() {
                    let age = now.duration_since(toast.created).as_secs_f32();
                    let shown = (age / 0.18)
                        .min((TOAST_SECONDS - age) / 0.3)
                        .clamp(0.0, 1.0);
                    let (color, icon) = match toast.kind {
                        ToastKind::Success => (p.success, Icon::Check),
                        ToastKind::Error => (p.danger, Icon::Alert),
                        ToastKind::Warning => (p.warning, Icon::Alert),
                        ToastKind::Info => (p.accent, Icon::Info),
                    };
                    ui.scope(|ui| {
                        ui.multiply_opacity(shown);
                        Frame::new()
                            .fill(p.popup)
                            .stroke(Stroke::new(1.0_f32, p.border_strong))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(16, 12))
                            .shadow(p.shadow)
                            .show(ui, |ui| {
                                ui.set_width(320.0);
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = 12.0;
                                    crate::icons::icon(ui, icon, 16.0, color);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&toast.message)
                                                .font(theme::regular(12.5))
                                                .color(p.text),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                    });
                }
            });
    }

    pub(super) fn show_confirm(&mut self, ctx: &Context, p: &Palette) {
        let shown = ctx.animate_bool_with_time(
            Id::new("backitup-confirm-shown"),
            self.confirm.is_some(),
            0.14,
        );
        let Some(action) = self.confirm.clone() else {
            return;
        };
        let (title, message, yes) = match &action {
            ConfirmAction::ClearHistory => (
                "Clear history?",
                "The list is removed. Your backup files stay.".to_string(),
                "Clear history",
            ),
            ConfirmAction::ClearSources => (
                "Remove everything?",
                "Nothing will be backed up until you add files again. Your files are not deleted."
                    .to_string(),
                "Remove all",
            ),
            ConfirmAction::ClearExclusions => (
                "Remove all exclusions?",
                "These items will be backed up again.".to_string(),
                "Remove all",
            ),
            ConfirmAction::Disconnect { name, .. } => (
                "Disconnect?",
                format!(
                    "{} will no longer be copied to {name}. Copies already there stay.",
                    if self.snapshot.plans.len() > 1 {
                        "Backups of every plan"
                    } else {
                        "Backups"
                    }
                ),
                "Disconnect",
            ),
            ConfirmAction::DeletePlan { name, .. } => (
                "Delete plan?",
                format!("{name} and its schedule are removed. History stays."),
                "Delete plan",
            ),
            ConfirmAction::ShortenHistory { days, dropped } => (
                "Keep fewer days?",
                format!(
                    "At the next backup, {} older than {} will be removed for good.",
                    plural(*dropped, "date"),
                    plural(*days as usize, "day")
                ),
                "Keep fewer",
            ),
            ConfirmAction::Reencrypt => (
                "Re-encrypt everything?",
                "The whole backup is rewritten with a new key. This needs free space about its size."
                    .to_string(),
                "Re-encrypt",
            ),
            ConfirmAction::Quit => (
                "Quit while working?",
                "The current job will be cancelled.".to_string(),
                "Quit",
            ),
            ConfirmAction::RemovePassword => (
                "Remove the password?",
                "This PC forgets it. Backups already made still need it to open. Earlier passwords stay, so a drive that was away can catch up."
                    .to_string(),
                "Remove",
            ),
            ConfirmAction::ResetSettings => (
                "Reset settings?",
                "Options return to how they started and the daily backup turns off. Where backups go, their password, your destinations and your history stay."
                    .to_string(),
                "Reset",
            ),
        };
        if matches!(action, ConfirmAction::Quit) {
            let answer = self.quit_window(ctx, p, title, &message, yes);
            return self.answer_confirm(ctx, action, answer);
        }
        egui::Area::new(Id::new("backitup-confirm-scrim"))
            .order(Order::Foreground)
            .fixed_pos(ctx.content_rect().min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(ctx.content_rect().size(), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::ZERO,
                    Color32::from_black_alpha((140.0 * shown) as u8),
                );
            });
        let mut answer = None;
        egui::Area::new(Id::new("backitup-confirm"))
            .order(Order::Foreground)
            .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, (1.0 - shown) * 8.0))
            .show(ctx, |ui| {
                ui.multiply_opacity(shown.max(0.05));
                Frame::new()
                    .fill(p.popup)
                    .stroke(Stroke::new(1.0_f32, p.border_strong))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(24))
                    .shadow(p.shadow)
                    .show(ui, |ui| {
                        if matches!(action, ConfirmAction::DeletePlan { .. }) {
                            ui.horizontal(|ui| {
                                toggle_switch(ui, p, &mut self.delete_backup_too, true);
                                ui.label("Also delete its backup file");
                            });
                            ui.add_space(12.0);
                        }
                        answer = confirm_body(ui, p, title, &message, yes)
                    });
            });
        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            answer = answer.or(Some(false));
        }
        self.answer_confirm(ctx, action, answer);
    }

    fn answer_confirm(&mut self, ctx: &Context, action: ConfirmAction, answer: Option<bool>) {
        if let Some(yes) = answer {
            self.confirm = None;
            if yes {
                self.confirm_action(ctx, action);
            }
        }
    }

    fn style_popup(&mut self, title: &str) {
        let Some(window) = crate::platform::own_window(title) else {
            return;
        };
        let dark = self.applied_theme == ThemePreference::Dark;
        let material = self.snapshot.config.general.window_material;
        let wanted = (window, dark, material);
        if !self.styled.contains(&wanted) {
            self.styled.retain(|(other, ..)| *other != window);
            self.styled.push(wanted);
            crate::platform::style_small_window(window, material, dark);
        }
    }

    fn quit_window(
        &mut self,
        ctx: &Context,
        p: &Palette,
        title: &str,
        message: &str,
        yes: &str,
    ) -> Option<bool> {
        let size = Vec2::new(408.0, TITLEBAR + 2.0 * JOB_MARGIN as f32 + 96.0);
        let mut builder = egui::ViewportBuilder::default()
            .with_title("Quit BackItUp")
            .with_decorations(false)
            .with_transparent(true)
            .with_inner_size(size)
            .with_resizable(false)
            .with_always_on_top();
        if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
            builder = builder.with_icon(icon);
        }
        let fill = p.bg;
        self.style_popup("Quit BackItUp");
        let logo = self.logo.id();
        let mut answer = None;
        ctx.show_viewport_immediate(
            egui::ViewportId::from_hash_of("backitup-quit"),
            builder,
            |ctx, class| {
                let body = Frame::new()
                    .fill(fill)
                    .inner_margin(Margin::same(JOB_MARGIN));
                if class == egui::ViewportClass::Embedded {
                    egui::Window::new("quit")
                        .title_bar(false)
                        .resizable(false)
                        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                        .frame(body)
                        .show(ctx, |ui| answer = confirm_body(ui, p, title, message, yes));
                    return;
                }
                let mut close = false;
                CentralPanel::default()
                    .frame(Frame::new().fill(fill))
                    .show(ctx, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        close = job_titlebar(ui, p, logo);
                        paint_sheet(ui, p);
                        body.show(ui, |ui| {
                            answer = confirm_body(ui, p, title, message, yes);
                        });
                    });
                if close
                    || ctx.input(|input| {
                        input.viewport().close_requested() || input.key_pressed(egui::Key::Escape)
                    })
                {
                    answer = Some(false);
                }
            },
        );
        answer
    }

    fn last_success(&self) -> Option<&backitup_store::BackupRun> {
        self.snapshot.latest_success.as_ref()
    }

    fn connected(&self, id: &str) -> bool {
        self.snapshot
            .connectors
            .iter()
            .any(|view| view.descriptor.id == id && view.status.connected)
    }

    // ---- Home ----

    fn page_home(&mut self, ui: &mut Ui, p: &Palette) {
        page_header(ui, p, "Home", |_| {});
        ui.add_space(8.0);

        let sources = self.snapshot.sources.len();
        let latest = self.snapshot.latest.as_ref();
        let (icon, color, title, detail) = match (latest, self.last_success()) {
            _ if sources == 0 => (
                Icon::Folder,
                p.accent,
                "Choose what to back up",
                "Add the folders and files you want to keep safe.".to_string(),
            ),
            (Some(run), _) if run.status == RunStatus::Failed => (
                Icon::Alert,
                p.danger,
                "The last backup failed",
                friendly_backup(run.error.as_deref().unwrap_or("Try again.")),
            ),
            (Some(run), _)
                if matches!(run.status, RunStatus::Cancelled | RunStatus::Interrupted) =>
            {
                (
                    Icon::Alert,
                    p.warning,
                    "The last backup didn't finish",
                    format!("Started {}. Back up again.", time_short(run.started_at)),
                )
            }
            (_, Some(run)) => (
                Icon::Check,
                p.success,
                "Your files are backed up",
                format!(
                    "Last backup {}  ·  {}",
                    time_short(run.started_at),
                    size_or_unchanged(run.archive_bytes)
                ),
            ),
            _ => (
                Icon::Shield,
                p.accent,
                "Ready for your first backup",
                format!("{} selected", plural(sources, "item")),
            ),
        };
        let mut run = false;
        let mut goto = None;
        let busy = self.is_busy();
        if let Some(version) = self.newer_version() {
            let downloading = self.update_download.is_some();
            let mut update = false;
            section(ui, p, "", |ui, card| {
                let label = "Update now";
                let width = button_width(ui, label, Some(Icon::Download));
                let detail = if downloading {
                    "Downloading. BackItUp will restart."
                } else {
                    "It takes a moment, and BackItUp restarts."
                };
                card.item(
                    ui,
                    (Icon::Download, p.accent),
                    &format!("BackItUp {version} is ready"),
                    detail,
                    p.text_muted,
                    width,
                    |ui| {
                        let primary = ButtonKind::Primary;
                        update = button(ui, p, label, Some(Icon::Download), primary, !downloading)
                            .clicked();
                    },
                );
            });
            if update {
                self.start_update(ui.ctx());
            }
        }
        section(ui, p, "", |ui, card| {
            let label = if sources == 0 {
                "Add files"
            } else {
                "Back up now"
            };
            let width = button_width(ui, label, Some(Icon::Bolt));
            card.item(
                ui,
                (icon, color),
                title,
                &detail,
                p.text_muted,
                width,
                |ui| {
                    let symbol = if sources == 0 { Icon::Plus } else { Icon::Bolt };
                    if button(ui, p, label, Some(symbol), ButtonKind::Primary, !busy).clicked() {
                        if sources == 0 {
                            goto = Some(Page::Files);
                        } else {
                            run = true;
                        }
                    }
                },
            );
        });

        let config = &self.snapshot.config;
        let schedule = if config.schedule.enabled {
            let times: Vec<String> = config.schedule.times().into_iter().map(clock).collect();
            format!("Every day at {}", times.join(", "))
        } else {
            "Off".to_string()
        };
        let folder = config.upload.copies_to(LOCAL);
        let mut places = Vec::new();
        if folder {
            places.push("A folder");
        }
        for id in [DRIVE, ONEDRIVE] {
            if config.upload.copies_to(id) {
                places.push(connector_name(id));
            }
        }
        let copy = match places.as_slice() {
            [] => "Off".to_string(),
            places => places.join(" and "),
        };
        let files = if sources == 0 {
            "Nothing yet".to_string()
        } else {
            plural(sources, "item")
        };
        let title = plans::label(&self.snapshot.plans, self.snapshot.plan).map_or_else(
            || "Overview".to_string(),
            |name| format!("Overview of {name}"),
        );
        section(ui, p, &title, |ui, card| {
            for (page, name, value) in [
                (Page::Files, "Files", files),
                (Page::Backup, "Daily backup", schedule),
                (Page::Destinations, "Extra copy", copy),
            ] {
                card.item(
                    ui,
                    (page.icon(), p.text_muted),
                    name,
                    &value,
                    p.text_muted,
                    CONTROL,
                    |ui| {
                        let tip = format!("Open {}", page.title());
                        if icon_button(ui, p, Icon::ChevronRight, &tip, true).clicked() {
                            goto = Some(page);
                        }
                    },
                );
            }
        });

        self.plans_section(ui, p);

        let mut restore = None;
        let names = self.snapshot.plans.clone();
        if !self.snapshot.backups.is_empty() {
            section(ui, p, "Recent", |ui, card| {
                for run in self.snapshot.backups.iter().take(3) {
                    let plan = plans::label(&names, run.plan_id);
                    run_item(ui, p, card, run, plan, &mut self.skipped_open, &mut restore);
                }
            });
        }
        if let Some((path, time)) = restore {
            self.restore_from(path, restore::At::Time(time));
        }
        if let Some(page) = goto {
            self.page = page;
        }
        if run {
            self.spawn_backup();
        }
    }

    // ---- Files ----

    fn add_sources(&mut self, paths: Vec<PathBuf>) {
        let mut added = 0usize;
        let mut failed = None;
        for path in &paths {
            match self.service.add_source(&path.to_string_lossy()) {
                Ok((_, true)) => added += 1,
                Ok((_, false)) => {}
                Err(err) => failed = Some(err.to_string()),
            }
        }
        if let Err(err) = self.reload() {
            self.toast(ToastKind::Error, err);
        }
        if let Some(err) = failed {
            self.toast(ToastKind::Error, format!("Couldn't add it. {err}"));
        } else if added == 0 && !paths.is_empty() {
            self.toast(ToastKind::Info, "Already in the list.");
        }
    }

    /// Leave out files and folders picked from disk.
    pub(super) fn add_excluded_paths(&mut self, paths: Vec<PathBuf>) {
        let mut added = 0usize;
        let mut failed = None;
        for path in &paths {
            match self.service.add_exclusion(&path.to_string_lossy()) {
                Ok(true) => added += 1,
                Ok(false) => {}
                Err(err) => failed = Some(err.to_string()),
            }
        }
        if let Err(err) = self.reload() {
            self.toast(ToastKind::Error, err);
        }
        if let Some(err) = failed {
            self.toast(ToastKind::Error, format!("Couldn't add it. {err}"));
        } else if added == 0 && !paths.is_empty() {
            self.toast(ToastKind::Info, "Already in the list.");
        }
    }

    fn add_exclusion_draft(&mut self) {
        let pattern = self.new_exclusion_draft.trim().to_string();
        if pattern.is_empty() {
            return;
        }
        if let Some(old) = self.editing_exclusion.clone() {
            match self.service.replace_exclusion(&old, &pattern) {
                Ok(changed) => {
                    // Gone meanwhile, so keep what was typed as a new one.
                    if !changed {
                        if let Err(err) = self.service.add_exclusion(&pattern) {
                            self.toast(ToastKind::Error, format!("Couldn't add it. {err}"));
                            return;
                        }
                    }
                    self.stop_editing_exclusion();
                    if let Err(err) = self.reload() {
                        self.toast(ToastKind::Error, err);
                    }
                }
                Err(err) => self.toast(ToastKind::Error, format!("Couldn't save it. {err}")),
            }
            return;
        }
        match self.service.add_exclusion(&pattern) {
            Ok(added) => {
                if let Err(err) = self.reload() {
                    self.toast(ToastKind::Error, err);
                }
                if added {
                    self.new_exclusion_draft.clear();
                } else {
                    self.toast(ToastKind::Info, "Already in the list.");
                }
            }
            Err(err) => self.toast(ToastKind::Error, format!("Couldn't add it. {err}")),
        }
    }

    fn stop_editing_exclusion(&mut self) {
        self.editing_exclusion = None;
        self.new_exclusion_draft.clear();
    }

    /// Whether the pickers above the Files tabs leave things out. Only on the
    /// Excluded tab: from Included and Size they add to the backup.
    pub(super) fn picks_exclusions(&self) -> bool {
        self.sources_tab == 1
    }

    fn page_files(&mut self, ui: &mut Ui, p: &Palette) {
        let idle = !self.is_busy();
        let included = self.sources_tab == 0;
        let sizing = self.sources_tab == SIZE_TAB;
        let any = if included {
            !self.snapshot.sources.is_empty()
        } else {
            !self.snapshot.exclusions.is_empty()
        };
        // Nothing on the Size tab is a list to empty.
        let any = any && !sizing;
        let mut folders = false;
        let mut files = false;
        let mut clear = false;
        page_header(ui, p, "Files", |ui| {
            let primary = ButtonKind::Primary;
            folders = button(ui, p, "Add folder", Some(Icon::Plus), primary, idle).clicked();
            let second = ButtonKind::Secondary;
            files = button(ui, p, "Add files", Some(Icon::File), second, idle).clicked();
            if any {
                clear = button(ui, p, "Remove all", None, ButtonKind::Quiet, idle).clicked();
            }
        });
        ui.add_space(8.0);
        self.plan_switcher(ui, p);
        let labels = [
            format!("Included ({})", self.snapshot.sources.len()),
            format!("Excluded ({})", self.snapshot.exclusions.len()),
        ];
        tabs(
            ui,
            p,
            &[&labels[0], &labels[1], "Size"],
            &mut self.sources_tab,
        );

        let mut remove = None;
        let mut add = false;
        let mut change = None;
        let mut cancel = false;
        if self.sources_tab == SIZE_TAB {
            self.size_section(ui, p, idle);
        } else if included {
            section(ui, p, "", |ui, card| {
                if self.snapshot.sources.is_empty() {
                    card.block(ui, |ui| {
                        crate::widgets::empty_state(
                            ui,
                            Icon::Folder,
                            p,
                            "Nothing to back up yet",
                            "Add a folder or some files to get started.",
                        );
                    });
                }
                for source in &self.snapshot.sources {
                    let path = Path::new(source);
                    let state = self.probe.state(path);
                    let icon = if state == Some(PathState::Folder) {
                        Icon::Folder
                    } else {
                        Icon::File
                    };
                    let (detail, color) = if state != Some(PathState::Missing) {
                        let parent = path.parent().map(|v| v.to_string_lossy().to_string());
                        (parent.unwrap_or_default(), p.text_faint)
                    } else {
                        ("No longer on this PC".to_string(), p.warning)
                    };
                    card.item(
                        ui,
                        (icon, p.text_muted),
                        &file_name_of(source),
                        &detail,
                        color,
                        CONTROL,
                        |ui| {
                            if icon_button(ui, p, Icon::X, "Remove", idle).clicked() {
                                remove = Some(source.clone());
                            }
                        },
                    );
                }
            });
        } else {
            let check = self.exclusion_check.line(
                ui.ctx(),
                &self.new_exclusion_draft,
                &self.snapshot.sources,
            );
            let editing = self.editing_exclusion.clone();
            let (label, action, icon) = match editing {
                Some(_) => ("Change this exclusion", "Save", Icon::Check),
                None => ("Leave out anything matching", "Add", Icon::Plus),
            };
            section(ui, p, "", |ui, card| {
                card.field(
                    ui,
                    label,
                    "A file, folder or pattern. Matches are not backed up.",
                    |ui| {
                        let ready = idle && !self.new_exclusion_draft.trim().is_empty();
                        let (field, clicked) = input_with_button(
                            ui,
                            p,
                            &mut self.new_exclusion_draft,
                            "A name, a pattern such as *.tmp, or a full path",
                            action,
                            icon,
                            ready,
                        );
                        add = clicked
                            || (field.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter)));
                        if let Some((line, warning)) = &check {
                            ui.add_space(8.0);
                            let color = if *warning { p.warning } else { p.text_muted };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(line)
                                        .font(theme::regular(12.0))
                                        .color(color),
                                )
                                .wrap(),
                            );
                        }
                        if editing.is_some() {
                            ui.add_space(8.0);
                            let quiet = ButtonKind::Quiet;
                            cancel = button(ui, p, "Cancel", None, quiet, true).clicked()
                                || ui.input(|input| input.key_pressed(egui::Key::Escape));
                        }
                    },
                );
                card.row(
                    ui,
                    "Follow .gitignore",
                    "Leaves out what your code projects ignore.",
                    40.0,
                    |ui| {
                        toggle_switch(ui, p, &mut self.backup_draft.respect_gitignore, true);
                    },
                );
                for pattern in &self.snapshot.exclusions {
                    card.item(
                        ui,
                        (Icon::X, p.text_muted),
                        pattern,
                        &exclusions::describe(pattern),
                        p.text_faint,
                        2.0 * CONTROL + 8.0,
                        |ui| {
                            // Laid out from the right.
                            if icon_button(ui, p, Icon::Trash, "Remove", idle).clicked() {
                                remove = Some(pattern.clone());
                            }
                            if icon_button(ui, p, Icon::Pencil, "Edit", idle).clicked() {
                                change = Some(pattern.clone());
                            }
                        },
                    );
                }
            });
        }

        if folders || files {
            let adds = !self.picks_exclusions();
            let title = match (adds, folders) {
                (true, true) => "Choose folders to back up",
                (true, false) => "Choose files to back up",
                (false, true) => "Choose folders to leave out",
                (false, false) => "Choose files to leave out",
            };
            self.pick(
                ui.ctx(),
                move |dialog| {
                    let dialog = dialog.set_title(title);
                    let picked = if folders {
                        dialog.pick_folders()
                    } else {
                        dialog.pick_files()
                    };
                    picked.unwrap_or_default()
                },
                move |app, _, picked| {
                    if adds {
                        app.add_sources(picked);
                    } else {
                        app.add_excluded_paths(picked);
                    }
                },
            );
        }
        if clear {
            self.confirm = Some(if included {
                ConfirmAction::ClearSources
            } else {
                ConfirmAction::ClearExclusions
            });
        }
        if add {
            self.add_exclusion_draft();
        }
        if let Some(pattern) = change {
            self.new_exclusion_draft = pattern.clone();
            self.editing_exclusion = Some(pattern);
        }
        if cancel || (!included && remove.is_some() && remove == self.editing_exclusion) {
            self.stop_editing_exclusion();
        }
        if let Some(item) = remove {
            let result = if included {
                self.service.remove_source(&item)
            } else {
                self.service.remove_exclusion(&item)
            };
            if let Err(err) = result {
                self.toast(ToastKind::Error, format!("Couldn't remove it. {err}"));
            }
            if let Err(err) = self.reload() {
                self.toast(ToastKind::Error, err);
            }
        }
    }

    // ---- Backup ----

    fn page_backup(&mut self, ui: &mut Ui, p: &Palette) {
        page_header(ui, p, "Backup", |_| {});
        ui.add_space(8.0);
        self.plan_switcher(ui, p);
        let idle = !self.is_busy();
        if let Some(problem) = &self.save_error {
            section(ui, p, "", |ui, card| {
                card.item(
                    ui,
                    (Icon::Alert, p.danger),
                    "Not saved",
                    problem,
                    p.danger,
                    0.0,
                    |_| {},
                );
            });
        }

        let mut choose = false;
        let mut open = false;
        let name_hint = format!(
            "One file, {}.bku, holds every date.",
            backitup_core::strip_archive_extensions(self.backup_draft.archive_name.trim())
        );
        let conflict = self.backup_conflict.clone();
        let mut adopt = false;
        if let Some(problem) = &conflict {
            section(ui, p, "", |ui, card| {
                let width = button_width(ui, "Continue it", None);
                card.row(ui, "The next backup will stop", problem, width, |ui| {
                    let kind = ButtonKind::Secondary;
                    adopt = button(ui, p, "Continue it", None, kind, idle).clicked();
                });
            });
        }
        section(ui, p, "Save to", |ui, card| {
            card.field(ui, "Folder", "Where backup files are saved.", |ui| {
                choose = input_with_button(
                    ui,
                    p,
                    &mut self.save_location_draft,
                    "Where backups are saved",
                    "Choose",
                    Icon::Folder,
                    true,
                )
                .1;
            });
            card.field(ui, "Name", &name_hint, |ui| {
                let width = ui.available_width();
                text_input(
                    ui,
                    p,
                    &mut self.backup_draft.archive_name,
                    backitup_core::DEFAULT_ARCHIVE_NAME,
                    width,
                    false,
                );
            });
            let width = button_width(ui, "Open folder", Some(Icon::External));
            let detail = "Each backup adds only what changed.";
            card.row(ui, "Backup file", detail, width, |ui| {
                let second = ButtonKind::Secondary;
                open = button(ui, p, "Open folder", Some(Icon::External), second, true).clicked();
            });
        });

        let mut schedule_changed = false;
        section(ui, p, "Schedule", |ui, card| {
            card.row(
                ui,
                "Back up every day",
                "Runs even when BackItUp is closed.",
                40.0,
                |ui| {
                    schedule_changed =
                        toggle_switch(ui, p, &mut self.schedule_enabled_draft, idle).changed();
                },
            );
            let hint = "24-hour clock. Separate several with commas.";
            card.row(ui, "Times", hint, 220.0, |ui| {
                let field = text_input(ui, p, &mut self.schedule_time_draft, "HH:MM", 220.0, false);
                if field.lost_focus() {
                    schedule_changed = true;
                }
            });
        });

        section(ui, p, "History", |ui, card| {
            let hint =
                "Every backup from these days can be restored, and the last one before them.";
            card.row(ui, "Keep history for (days)", hint, 88.0, |ui| {
                ui.spacing_mut().interact_size = Vec2::new(88.0, CONTROL);
                ui.add(
                    egui::DragValue::new(&mut self.backup_draft.keep_days).range(1..=MAX_KEEP_DAYS),
                );
            });
        });

        let has_password = self.snapshot.archive_password_set;
        let mut store = false;
        let mut forget = false;
        let mut copy_now = false;
        let mut reencrypt = false;
        let has_file = matches!(self.service.backup_file(), Ok(Some(_)));
        let destination = self.copy_states.first().map(|(id, _)| id.clone());
        section(ui, p, "Protection", |ui, card| {
            let needed = self.backup_draft.encrypt && !has_password;
            let hint = if needed {
                "Save a password below before the next backup."
            } else {
                "Without the password, a backup cannot be opened. Turning this on or off applies at the next backup."
            };
            card.row(ui, "Protect with a password", hint, 40.0, |ui| {
                toggle_switch(ui, p, &mut self.backup_draft.encrypt, true);
            });
            if self.backup_draft.encrypt || has_password {
                let label = if has_password {
                    "New password"
                } else {
                    "Password"
                };
                card.field(
                    ui,
                    label,
                    "Needed to open the backup. It cannot be recovered.",
                    |ui| {
                        let width = ui.available_width();
                        text_input(
                            ui,
                            p,
                            &mut self.archive_password_draft,
                            "Type a password",
                            width,
                            true,
                        );
                    },
                );
                // It cannot be recovered, so one slip must not be enough.
                let typed = &self.archive_password_draft;
                let differs = !self.archive_password_again.is_empty()
                    && self.archive_password_again != *typed;
                let ready = idle && !typed.is_empty() && self.archive_password_again == *typed;
                let hint = if differs {
                    "The two don't match."
                } else {
                    "Both must match."
                };
                card.field(ui, "Type it again", hint, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let width = ui.available_width()
                            - button_width(ui, "Save password", Some(Icon::Check))
                            - 8.0;
                        text_input(
                            ui,
                            p,
                            &mut self.archive_password_again,
                            "The same password",
                            width,
                            true,
                        );
                        let second = ButtonKind::Secondary;
                        store = button(ui, p, "Save password", Some(Icon::Check), second, ready)
                            .clicked();
                    });
                });
            }
            if has_password && self.password_changed {
                let width = if destination.is_some() {
                    button_width(ui, "Copy now", Some(Icon::Upload))
                } else {
                    0.0
                };
                card.row(
                    ui,
                    "The new password applies on this PC now",
                    "Other copies change at their next backup. If the old password got out, use Re-encrypt too.",
                    width,
                    |ui| {
                        if destination.is_some() {
                            let kind = ButtonKind::Secondary;
                            copy_now =
                                button(ui, p, "Copy now", Some(Icon::Upload), kind, idle).clicked();
                        }
                    },
                );
            }
            if has_password && self.backup_draft.encrypt && has_file {
                let width = button_width(ui, "Re-encrypt", None);
                let hint = "Use this if a password got out. Rewrites the whole backup.";
                card.row(ui, "Re-encrypt everything", hint, width, |ui| {
                    let kind = ButtonKind::Secondary;
                    reencrypt = button(ui, p, "Re-encrypt", None, kind, idle).clicked();
                });
            }
            if has_password {
                let width = button_width(ui, "Remove", None);
                card.row(
                    ui,
                    "A password is saved",
                    "Used for your next backups.",
                    width,
                    |ui| {
                        forget = button(ui, p, "Remove", None, ButtonKind::Danger, idle).clicked();
                    },
                );
            }
        });

        advanced(ui, p, &mut self.backup_advanced);
        if self.backup_advanced {
            section(ui, p, "", |ui, card| {
                card.row(
                    ui,
                    "Skip files that can't be read",
                    "Keeps going when a file is in use. Skipped files are listed in History.",
                    40.0,
                    |ui| {
                        toggle_switch(ui, p, &mut self.backup_draft.skip_files_on_error, true);
                    },
                );
                card.row(
                    ui,
                    "Preloading",
                    "Reads small files ahead for a faster backup. Uses more memory.",
                    40.0,
                    |ui| {
                        toggle_switch(ui, p, &mut self.backup_draft.allow_file_preload, true);
                    },
                );
                if self.backup_draft.allow_file_preload {
                    let installed = backitup_engine::memory().0 as f64 / f64::from(1u32 << 30);
                    let automatic = format!("Auto ({:.1})", installed / 4.0);
                    let most = (installed * 0.75).max(1.0);
                    card.row(
                        ui,
                        "Memory to use (GB)",
                        "Reading ahead rarely needs more than 0.1 GB, so a higher number changes nothing.",
                        112.0,
                        |ui| {
                            ui.spacing_mut().interact_size = Vec2::new(112.0, CONTROL);
                            ui.add(
                                egui::DragValue::new(&mut self.backup_draft.preload_cache_gb)
                                    .range(0.0..=most)
                                    .speed(0.25)
                                    .custom_formatter(move |value, _| {
                                        if value <= 0.0 {
                                            automatic.clone()
                                        } else {
                                            format!("{value:.2}")
                                        }
                                    }),
                            );
                        },
                    );
                }
                card.field(
                    ui,
                    "Run after a successful backup",
                    "Starts a program of yours when a backup works.",
                    |ui| {
                        hook_fields(ui, p, &mut self.backup_draft.on_success);
                    },
                );
                card.field(
                    ui,
                    "Run after a failed backup",
                    "Starts a program of yours when a backup fails.",
                    |ui| {
                        hook_fields(ui, p, &mut self.backup_draft.on_failure);
                    },
                );
            });
        }

        if choose {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog.set_title("Choose where backups are saved");
                    dialog.pick_folder().into_iter().collect()
                },
                |app, _, picked| {
                    if let Some(folder) = picked.first() {
                        app.save_location_draft = folder.to_string_lossy().to_string();
                    }
                },
            );
        }
        if open {
            let folder = PathBuf::from(self.save_location_draft.trim());
            self.open_reporting(&folder);
        }
        if schedule_changed {
            self.apply_schedule_draft();
        }
        if adopt {
            match self.service.adopt_backup_file() {
                Ok(()) => {
                    self.check_backup_files();
                    self.toast(ToastKind::Success, "This plan will continue that file.");
                }
                Err(err) => self.toast(ToastKind::Error, err.to_string()),
            }
        }
        if reencrypt {
            self.confirm = Some(ConfirmAction::Reencrypt);
        }
        if copy_now {
            self.spawn_upload(destination);
        }
        if store {
            match self
                .service
                .set_archive_password(&self.archive_password_draft)
            {
                Ok(()) => {
                    self.password_changed = has_password;
                    self.archive_password_draft.clear();
                    self.archive_password_again.clear();
                    self.snapshot.archive_password_set = true;
                    self.check_backup_files();
                    self.toast(ToastKind::Success, "Password saved.");
                }
                Err(err) => self.toast(
                    ToastKind::Error,
                    format!("Couldn't save the password. {err}"),
                ),
            }
        }
        if forget {
            self.confirm = Some(ConfirmAction::RemovePassword);
        }
    }

    // ---- Destinations ----

    fn page_destinations(&mut self, ui: &mut Ui, p: &Palette) {
        page_header(ui, p, "Destinations", |_| {});
        ui.add_space(8.0);
        self.plan_switcher(ui, p);
        if self.snapshot.plans.len() > 1 {
            let note = "The folder and accounts are shared by all plans. What each plan copies is its own.";
            ui.label(egui::RichText::new(note).color(p.text_muted));
            ui.add_space(12.0);
        }
        let idle = !self.is_busy();
        let views = self.snapshot.connectors.clone();
        let local = views.iter().find(|view| view.descriptor.id == LOCAL);
        let drive = views.iter().find(|view| view.descriptor.id == DRIVE);
        let onedrive = views.iter().find(|view| view.descriptor.id == ONEDRIVE);
        let local_on = self.connected(LOCAL);
        let states = self.copy_states.clone();
        let mut replace = None;

        let mut connect_folder = false;
        let mut choose = false;
        let mut copy_to = None;
        let mut disconnect = None;
        section(ui, p, "Folder", |ui, card| {
            card.field(
                ui,
                "Keep a second copy on another drive or network share",
                "The folder that gets the copy.",
                |ui| {
                    let (field, clicked) = input_with_button(
                        ui,
                        p,
                        &mut self.local_dir_draft,
                        r"For example E:\Backups or \\server\backups",
                        "Choose",
                        Icon::Folder,
                        idle,
                    );
                    choose = clicked;
                    if field.lost_focus() {
                        connect_folder = true;
                    }
                },
            );
            if let Some(view) = local {
                if view.status.configured && !view.status.connected && view.record.is_some() {
                    card.item(
                        ui,
                        (Icon::Alert, p.warning),
                        "Not connected",
                        "Choose the folder again to use it.",
                        p.text_muted,
                        0.0,
                        |_| {},
                    );
                }
            }
            if local_on {
                destination_actions(
                    ui,
                    p,
                    card,
                    "Connected",
                    idle,
                    LOCAL,
                    &mut copy_to,
                    &mut disconnect,
                );
                copy_status(ui, p, card, &states, LOCAL, idle, &mut replace);
                copy_options(ui, p, card, &mut self.upload_draft, LOCAL, idle);
                let note = "Reads the copy back to make sure it matches.";
                card.row(ui, "Check each copy", note, 40.0, |ui| {
                    if toggle_switch(ui, p, &mut self.local_verify_draft, idle).changed() {
                        connect_folder = true;
                    }
                });
            }
        });

        let mut sign_in = false;
        let mut key_file = false;
        section(ui, p, "Google Drive", |ui, card| {
            let account = drive
                .filter(|view| view.status.connected)
                .map(|view| view.status.detail.clone());
            if let Some(account) = account {
                destination_actions(
                    ui,
                    p,
                    card,
                    &account,
                    idle,
                    DRIVE,
                    &mut copy_to,
                    &mut disconnect,
                );
                copy_status(ui, p, card, &states, DRIVE, idle, &mut replace);
                copy_options(ui, p, card, &mut self.upload_draft, DRIVE, idle);
            } else if self.cloud_ready(DRIVE) {
                let width = button_width(ui, "Connect", Some(Icon::External));
                card.row(
                    ui,
                    "Connect your Google account",
                    "Your browser opens so you can sign in.",
                    width,
                    |ui| {
                        let primary = ButtonKind::Primary;
                        sign_in =
                            button(ui, p, "Connect", Some(Icon::External), primary, idle).clicked();
                    },
                );
            } else {
                let width = button_width(ui, "Add key file", Some(Icon::File));
                card.row(
                    ui,
                    "Not set up in this version",
                    "Add a Google key file (.json) to turn it on.",
                    width,
                    |ui| {
                        let second = ButtonKind::Secondary;
                        key_file =
                            button(ui, p, "Add key file", Some(Icon::File), second, idle).clicked();
                    },
                );
            }
        });

        let mut microsoft = false;
        // Nothing is shown while OneDrive is switched off.
        let offered = onedrive.is_some_and(|view| view.descriptor.available);
        let mut onedrive_card = |ui: &mut Ui, card: &mut Card| {
            let account = onedrive
                .filter(|view| view.status.connected)
                .map(|view| view.status.detail.clone());
            if let Some(account) = account {
                destination_actions(
                    ui,
                    p,
                    card,
                    &account,
                    idle,
                    ONEDRIVE,
                    &mut copy_to,
                    &mut disconnect,
                );
                copy_status(ui, p, card, &states, ONEDRIVE, idle, &mut replace);
                copy_options(ui, p, card, &mut self.upload_draft, ONEDRIVE, idle);
            } else if self.cloud_ready(ONEDRIVE) {
                let width = button_width(ui, "Connect", Some(Icon::External));
                card.row(
                    ui,
                    "Connect your Microsoft account",
                    "Your browser opens so you can sign in.",
                    width,
                    |ui| {
                        let primary = ButtonKind::Primary;
                        microsoft =
                            button(ui, p, "Connect", Some(Icon::External), primary, idle).clicked();
                    },
                );
            } else {
                card.row(
                    ui,
                    "Not set up in this version",
                    "OneDrive will be turned on in a later update.",
                    0.0,
                    |_| {},
                );
            }
        };
        if offered {
            section(ui, p, "OneDrive", &mut onedrive_card);
        }

        advanced(ui, p, &mut self.copy_advanced);
        if self.copy_advanced {
            section(ui, p, "", |ui, card| {
                card.field(
                    ui,
                    "Run after a successful copy",
                    "Starts a program of yours when a copy works.",
                    |ui| {
                        hook_fields(ui, p, &mut self.upload_draft.on_success);
                    },
                );
                card.field(
                    ui,
                    "Run after a failed copy",
                    "Starts a program of yours when a copy fails.",
                    |ui| {
                        hook_fields(ui, p, &mut self.upload_draft.on_failure);
                    },
                );
            });
        }

        if choose {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog.set_title("Choose a folder for the second copy");
                    dialog.pick_folder().into_iter().collect()
                },
                |app, _, picked| {
                    if let Some(folder) = picked.first() {
                        app.local_dir_draft = folder.to_string_lossy().to_string();
                        app.connect_folder();
                    }
                },
            );
        }
        if connect_folder {
            self.connect_folder();
        }
        if sign_in {
            self.spawn_connect(DRIVE, json!({}));
        }
        if microsoft {
            self.spawn_connect(ONEDRIVE, json!({}));
        }
        if key_file {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog
                        .set_title("Choose your Google key file")
                        .add_filter("Key file", &["json"]);
                    dialog.pick_file().into_iter().collect()
                },
                |app, _, picked| {
                    let Some(file) = picked.first() else {
                        return;
                    };
                    match read_google_client_json(file) {
                        Ok((id, secret)) => {
                            app.spawn_connect(
                                DRIVE,
                                json!({"client_id": id, "client_secret": secret}),
                            );
                        }
                        Err(err) => app.toast(ToastKind::Error, err),
                    }
                },
            );
        }
        if let Some(id) = copy_to {
            self.spawn_upload(Some(id.to_string()));
        }
        if let Some(id) = replace {
            match self.service.replace_copy(id) {
                Ok(()) => self.spawn_upload(Some(id.to_string())),
                Err(err) => self.toast(ToastKind::Error, err.to_string()),
            }
        }
        if let Some(id) = disconnect {
            self.confirm = Some(ConfirmAction::Disconnect {
                id: id.to_string(),
                name: connector_name(id).to_string(),
            });
        }
    }

    /// Whether signing in can start without being given anything first.
    fn cloud_ready(&self, id: &str) -> bool {
        let bundled = match id {
            DRIVE => backitup_connectors::google_has_bundled_client(),
            _ => backitup_connectors::onedrive_has_bundled_client(),
        };
        bundled
            || self.snapshot.connectors.iter().any(|view| {
                view.descriptor.id == id
                    && view.record.as_ref().is_some_and(|record| {
                        record
                            .settings
                            .get("client_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| !id.is_empty())
                    })
            })
    }

    /// Connect the folder in the draft, if it differs from what is saved.
    pub(super) fn connect_folder(&mut self) {
        let folder = self.local_dir_draft.trim().to_string();
        if folder.is_empty() {
            return;
        }
        let saved = self
            .snapshot
            .connectors
            .iter()
            .find(|view| view.descriptor.id == LOCAL)
            .filter(|view| view.status.connected)
            .and_then(|view| view.record.as_ref())
            .map(|record| record.settings.clone());
        let same = saved.is_some_and(|settings| {
            settings.get("destination_dir").and_then(Value::as_str) == Some(folder.as_str())
                && settings.get("verify_copy").and_then(Value::as_bool)
                    == Some(self.local_verify_draft)
        });
        if !same {
            let verify = self.local_verify_draft;
            self.spawn_connect(
                LOCAL,
                json!({"destination_dir": folder, "verify_copy": verify}),
            );
        }
    }

    // ---- Tools ----

    fn page_tools(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        page_header(ui, p, "Tools", |_| {});
        ui.add_space(8.0);
        tabs(ui, p, &["Compress", "Extract"], &mut self.tool_tab);
        match self.tool_tab {
            0 => self.tool_compress(ui, p, ctx),
            _ => self.tool_extract(ui, p),
        }
    }

    pub(super) fn choose_archive(&mut self, path: PathBuf) {
        self.archive_path_draft = path.to_string_lossy().to_string();
        self.archive_result = None;
        self.inspect_current_archive();
    }

    /// Restoring an older ZIP or TAR.ZST backup.
    pub(super) fn tool_restore(&mut self, ui: &mut Ui, p: &Palette) {
        let idle = !self.is_busy();
        let mut choose = false;
        let mut inspect = false;
        let mut check = false;
        section(ui, p, "Backup", |ui, card| {
            card.field(ui, "File", "The backup or ZIP file to open.", |ui| {
                let (field, clicked) = input_with_button(
                    ui,
                    p,
                    &mut self.archive_path_draft,
                    "A .zip or .tar.zst file",
                    "Choose",
                    Icon::Archive,
                    idle,
                );
                choose = clicked;
                if field.changed() {
                    self.archive_info = None;
                    self.archive_result = None;
                }
                if field.lost_focus() {
                    inspect = true;
                }
            });
            let reading = matches!(
                &self.inspecting,
                Some((path, _)) if path == self.archive_path_draft.trim()
            );
            if reading {
                card.row(ui, "Contents", "Reading the backup...", 0.0, |_| {});
            } else if let Some(info) = &self.archive_info {
                let detail = format!(
                    "{}  ·  {} unpacked",
                    plural(info.files as usize, "file"),
                    format_bytes(info.total_uncompressed_bytes)
                );
                let width = button_width(ui, "Check for damage", Some(Icon::Shield));
                card.row(ui, "Contents", &detail, width, |ui| {
                    let second = ButtonKind::Secondary;
                    check = button(ui, p, "Check for damage", Some(Icon::Shield), second, idle)
                        .clicked();
                });
            }
        });

        let mut browse = false;
        let mut extract = false;
        section(ui, p, "Restore to", |ui, card| {
            card.field(ui, "Folder", "Where the files are put.", |ui| {
                browse = input_with_button(
                    ui,
                    p,
                    &mut self.restore_dest_draft,
                    "Where the files go",
                    "Choose",
                    Icon::Folder,
                    idle,
                )
                .1;
            });
            card.row(
                ui,
                "Replace existing files",
                "Off keeps files that are already there.",
                40.0,
                |ui| {
                    toggle_switch(ui, p, &mut self.overwrite_restore, idle);
                },
            );
            card.block(ui, |ui| {
                right_panel(ui, CONTROL, Align::Center, |ui| {
                    let ready = idle && !self.archive_path_draft.trim().is_empty();
                    let primary = ButtonKind::Primary;
                    extract = button(ui, p, "Restore files", Some(Icon::Download), primary, ready)
                        .clicked();
                });
            });
        });

        let mut open = None;
        if let Some(result) = &self.archive_result {
            section(ui, p, "Result", |ui, card| match result {
                ArchiveOpResult::Verified(report) => {
                    let (icon, color, title) = if report.warnings.is_empty() {
                        (Icon::Check, p.success, "No damage found")
                    } else {
                        (Icon::Alert, p.warning, "Some problems were found")
                    };
                    let detail = report.warnings.first().cloned().unwrap_or_else(|| {
                        format!("{} checked", format_bytes(report.bytes_checked))
                    });
                    card.item(ui, (icon, color), title, &detail, p.text_muted, 0.0, |_| {});
                }
                ArchiveOpResult::Extracted(outcome) => {
                    let mut detail = format!(
                        "{} restored",
                        plural(outcome.files_extracted as usize, "file")
                    );
                    if outcome.skipped_existing > 0 {
                        detail.push_str(&format!(
                            "  ·  {} kept as they were",
                            outcome.skipped_existing
                        ));
                    }
                    let width = button_width(ui, "Open folder", Some(Icon::External));
                    card.item(
                        ui,
                        (Icon::Check, p.success),
                        "Restore finished",
                        &detail,
                        p.text_muted,
                        width,
                        |ui| {
                            let second = ButtonKind::Secondary;
                            if button(ui, p, "Open folder", Some(Icon::External), second, true)
                                .clicked()
                            {
                                open = Some(outcome.destination.clone());
                            }
                        },
                    );
                }
            });
        }

        if choose {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog
                        .set_title("Choose a backup")
                        .add_filter("Backups", &["zip", "zst", "zstd", "age"]);
                    dialog.pick_file().into_iter().collect()
                },
                |app, _, picked| {
                    if let Some(file) = picked.into_iter().next() {
                        app.choose_archive(file);
                    }
                },
            );
        }
        if inspect && self.archive_info.is_none() && !self.archive_path_draft.trim().is_empty() {
            self.inspect_current_archive();
        }
        if browse {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog.set_title("Choose where restored files go");
                    dialog.pick_folder().into_iter().collect()
                },
                |app, _, picked| {
                    if let Some(folder) = picked.first() {
                        app.restore_dest_draft = folder.to_string_lossy().to_string();
                    }
                },
            );
        }
        if check {
            self.spawn_verify();
        }
        if extract {
            self.spawn_extract();
        }
        if let Some(folder) = open {
            self.open_reporting(&folder);
        }
    }

    pub(super) fn add_compress_items(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if !self.compress_items.contains(&path) {
                self.compress_items.push(path);
            }
        }
    }

    /// How the Compress tool, and Compress in Explorer, make archives.
    fn compress_options(&mut self, ui: &mut Ui, p: &Palette) {
        section(ui, p, "", |ui, card| {
            let hint = "ZIP opens anywhere. TAR.ZST is smaller.";
            card.row(ui, "Format", hint, 176.0, |ui| {
                let mut format = usize::from(self.backup_draft.format == ArchiveFormat::TarZst);
                if segmented(ui, p, &["ZIP", "TAR.ZST"], &mut format, true) {
                    self.backup_draft.format = [ArchiveFormat::Zip, ArchiveFormat::TarZst][format];
                }
            });
            let hint = "Higher is smaller and slower.";
            card.row(ui, "Compression", hint, 264.0, |ui| {
                let levels = [
                    CompressionLevel::None,
                    CompressionLevel::Fast,
                    CompressionLevel::Normal,
                    CompressionLevel::High,
                ];
                let mut level = levels
                    .iter()
                    .position(|item| *item == self.backup_draft.compression)
                    .unwrap_or(0);
                if segmented(ui, p, &["None", "Fast", "Normal", "High"], &mut level, true) {
                    self.backup_draft.compression = levels[level];
                }
            });
            if self.snapshot.archive_password_set || self.snapshot.config.backup.encrypt {
                let hint = "Only your saved password opens it. Also used by the right-click menu.";
                card.row(ui, "Protect with your password", hint, 40.0, |ui| {
                    let mut protect = self.protects_archives();
                    if toggle_switch(ui, p, &mut protect, true).changed() {
                        self.compress_protect = Some(protect);
                    }
                });
            }
        });
    }

    fn tool_compress(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        let idle = !self.is_busy();
        let mut files = false;
        let mut folders = false;
        let mut clear = false;
        let mut go = false;
        let mut remove = None;
        self.compress_options(ui, p);
        section(ui, p, "", |ui, card| {
            card.block(ui, |ui| {
                ui.horizontal(|ui| {
                    let second = ButtonKind::Secondary;
                    files = button(ui, p, "Add files", Some(Icon::File), second, idle).clicked();
                    folders =
                        button(ui, p, "Add folders", Some(Icon::Folder), second, idle).clicked();
                    right_panel(ui, CONTROL, Align::Center, |ui| {
                        let ready = idle && !self.compress_items.is_empty();
                        let primary = ButtonKind::Primary;
                        go = button(ui, p, "Compress", Some(Icon::Archive), primary, ready)
                            .clicked();
                        if ready {
                            clear = button(ui, p, "Clear list", None, ButtonKind::Quiet, idle)
                                .clicked();
                        }
                    });
                });
            });
            picked_items(
                ui,
                p,
                card,
                &self.compress_items,
                &mut self.probe,
                "Add what you want in one archive.",
                &mut remove,
            );
        });
        let mut show = None;
        if let Some(path) = &self.last_compressed {
            section(ui, p, "Result", |ui, card| {
                let width = button_width(ui, "Show file", Some(Icon::External));
                card.item(
                    ui,
                    (Icon::Check, p.success),
                    &file_name_of(&path.to_string_lossy()),
                    &path.to_string_lossy(),
                    p.text_faint,
                    width,
                    |ui| {
                        let second = ButtonKind::Secondary;
                        if button(ui, p, "Show file", Some(Icon::External), second, true).clicked()
                        {
                            show = Some(path.clone());
                        }
                    },
                );
            });
        }
        if files {
            self.pick(
                ui.ctx(),
                |dialog| dialog.pick_files().unwrap_or_default(),
                |app, _, picked| app.add_compress_items(picked),
            );
        }
        if folders {
            self.pick(
                ui.ctx(),
                |dialog| dialog.pick_folders().unwrap_or_default(),
                |app, _, picked| app.add_compress_items(picked),
            );
        }
        if let Some(path) = remove {
            self.compress_items.retain(|item| item != &path);
        }
        if clear {
            self.compress_items.clear();
        }
        if go {
            let items = self.compress_items.clone();
            self.spawn_quick_compress(&items, ctx);
        }
        if let Some(path) = show {
            self.show_reporting(&path);
        }
    }

    fn tool_extract(&mut self, ui: &mut Ui, p: &Palette) {
        let idle = !self.is_busy();
        let mut add = false;
        let mut go = false;
        let mut remove = None;
        section(ui, p, "", |ui, card| {
            card.block(ui, |ui| {
                ui.horizontal(|ui| {
                    let second = ButtonKind::Secondary;
                    add =
                        button(ui, p, "Add archives", Some(Icon::Archive), second, idle).clicked();
                    right_panel(ui, CONTROL, Align::Center, |ui| {
                        let ready = idle && !self.extract_items.is_empty();
                        let primary = ButtonKind::Primary;
                        go = button(ui, p, "Extract", Some(Icon::Download), primary, ready)
                            .clicked();
                    });
                });
            });
            picked_items(
                ui,
                p,
                card,
                &self.extract_items,
                &mut self.probe,
                "Each archive is extracted into a new folder beside it.",
                &mut remove,
            );
        });
        if add {
            self.pick(
                ui.ctx(),
                |dialog| {
                    let dialog = dialog.add_filter("Archives", &["zip", "zst", "zstd", "age"]);
                    dialog.pick_files().unwrap_or_default()
                },
                |app, _, picked| {
                    for path in picked {
                        if !app.extract_items.contains(&path) {
                            app.extract_items.push(path);
                        }
                    }
                },
            );
        }
        if let Some(path) = remove {
            self.extract_items.retain(|item| item != &path);
        }
        if go {
            let items = self.extract_items.clone();
            self.spawn_quick_decompress(&items);
        }
    }

    // ---- History ----

    fn page_history(&mut self, ui: &mut Ui, p: &Palette) {
        let any = !self.snapshot.backups.is_empty() || !self.snapshot.transfers.is_empty();
        let was = (self.activity_tab, self.history_filter);
        let idle = !self.is_busy();
        let mut clear = false;
        page_header(ui, p, "History", |ui| {
            if any {
                clear = button(ui, p, "Clear history", None, ButtonKind::Quiet, idle).clicked();
            }
        });
        ui.add_space(8.0);
        let mut tab = usize::from(self.activity_tab == ActivityTab::Uploads);
        let mut filter = match self.history_filter {
            HistoryFilter::All => 0,
            HistoryFilter::Success => 1,
            HistoryFilter::Failed => 2,
        };
        let mut filtered = false;
        ui.horizontal(|ui| {
            ui.allocate_ui(Vec2::new(200.0, CONTROL), |ui| {
                segmented(ui, p, &["Backups", "Copies"], &mut tab, true);
            });
            right_panel(ui, CONTROL, Align::Center, |ui| {
                ui.allocate_ui(Vec2::new(240.0, CONTROL), |ui| {
                    filtered = segmented(ui, p, &["All", "Succeeded", "Failed"], &mut filter, true);
                });
            });
        });
        ui.add_space(16.0);
        self.activity_tab = if tab == 0 {
            ActivityTab::Backups
        } else {
            ActivityTab::Uploads
        };

        if filtered {
            self.history_filter = [
                HistoryFilter::All,
                HistoryFilter::Success,
                HistoryFilter::Failed,
            ][filter];
        }
        if was != (self.activity_tab, self.history_filter) {
            self.load_history(0);
        }
        let mut restore = None;
        section(ui, p, "", |ui, card| {
            let (empty, title) = match self.activity_tab {
                ActivityTab::Backups => (self.history.backups.is_empty(), "No backups to show"),
                ActivityTab::Uploads => (self.history.transfers.is_empty(), "No copies to show"),
            };
            if empty {
                card.block(ui, |ui| {
                    crate::widgets::empty_state(
                        ui,
                        Icon::Clock,
                        p,
                        title,
                        "They appear here after they run.",
                    );
                });
                return;
            }
            let names = self.snapshot.plans.clone();
            match self.activity_tab {
                ActivityTab::Backups => {
                    for run in &self.history.backups {
                        let plan = plans::label(&names, run.plan_id);
                        run_item(ui, p, card, run, plan, &mut self.skipped_open, &mut restore);
                    }
                }
                ActivityTab::Uploads => {
                    for transfer in &self.history.transfers {
                        let (color, icon, _) = run_state(p, transfer.status);
                        let detail = match &transfer.error {
                            Some(error) => friendly(error),
                            None => format!(
                                "{}  ·  {}",
                                time_short(transfer.started_at),
                                format_bytes(transfer.bytes_sent)
                            ),
                        };
                        let place = match transfer.connector_id.as_str() {
                            DRIVE => "Google Drive",
                            ONEDRIVE => "OneDrive",
                            _ => "Folder",
                        };
                        let detail_color = if transfer.error.is_some() {
                            p.danger
                        } else {
                            p.text_muted
                        };
                        card.item(
                            ui,
                            (icon, color),
                            &format!("{}  ·  {place}", transfer.remote_name),
                            &detail,
                            detail_color,
                            0.0,
                            |_| {},
                        );
                        if !transfer.freed.is_empty() {
                            freed_note(ui, p, card, "copy", &transfer.freed);
                        }
                    }
                }
            }
        });

        if clear {
            self.confirm = Some(ConfirmAction::ClearHistory);
        }
        let (page, pages) = (self.history.page, self.history.pages);
        if pages > 1 {
            let mut turn = None;
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let second = ButtonKind::Secondary;
                if button(ui, p, "Newer", None, second, page > 0).clicked() {
                    turn = Some(page - 1);
                }
                if button(ui, p, "Older", None, second, page + 1 < pages).clicked() {
                    turn = Some(page + 1);
                }
                ui.label(
                    egui::RichText::new(format!("Page {} of {pages}", page + 1))
                        .font(theme::regular(12.0))
                        .color(p.text_muted),
                );
            });
            if let Some(page) = turn {
                self.load_history(page);
            }
        }
        if let Some((path, time)) = restore {
            self.restore_from(path, restore::At::Time(time));
        }
    }

    // ---- Settings ----

    /// Says why the window styles are greyed out, when they are.
    fn window_style_hint(&self) -> &'static str {
        if self.solid {
            "Not available with this PC's graphics."
        } else if self.style_refused {
            "Needs Windows 11, version 22H2 or newer."
        } else {
            "How much of your desktop shows through."
        }
    }

    /// What to say under the graphics choice.
    fn graphics_hint(&self) -> &'static str {
        let running = if self.directx {
            GraphicsApi::DirectX
        } else {
            GraphicsApi::OpenGl
        };
        match (self.started_graphics, running) {
            (GraphicsApi::DirectX, GraphicsApi::OpenGl) => "DirectX couldn't start on this PC.",
            (GraphicsApi::OpenGl, GraphicsApi::DirectX) => "OpenGL couldn't start on this PC.",
            _ => "What draws the window. Applies when BackItUp next opens.",
        }
    }

    fn page_settings(&mut self, ui: &mut Ui, p: &Palette, ctx: &Context) {
        page_header(ui, p, "Settings", |_| {});
        ui.add_space(8.0);
        let mut theme_choice =
            usize::from(self.snapshot.config.general.theme == ThemePreference::Light);
        let mut material = WindowMaterial::ALL
            .iter()
            .position(|item| *item == self.snapshot.config.general.window_material)
            .unwrap_or(0);
        let mut theme_changed = false;
        let mut material_changed = false;
        let mut graphics =
            usize::from(self.snapshot.config.general.graphics == GraphicsApi::DirectX);
        let mut graphics_changed = false;
        let see_through = !self.solid && !self.style_refused;
        if !see_through {
            material = WindowMaterial::ALL.len() - 1;
        }
        let style_hint = self.window_style_hint();
        let graphics_hint = self.graphics_hint();
        section(ui, p, "Appearance", |ui, card| {
            card.row(ui, "Theme", "Light or dark colours.", 176.0, |ui| {
                theme_changed = segmented(ui, p, &["Dark", "Light"], &mut theme_choice, true);
            });
            card.row(ui, "Window style", style_hint, 320.0, |ui| {
                let labels = WindowMaterial::ALL.map(WindowMaterial::label);
                material_changed = segmented(ui, p, &labels, &mut material, see_through);
            });
            card.row(ui, "Graphics", graphics_hint, 264.0, |ui| {
                let labels = GraphicsApi::ALL.map(GraphicsApi::label);
                graphics_changed = segmented(ui, p, &labels, &mut graphics, true);
            });
        });
        if theme_changed {
            self.save_general_theme([ThemePreference::Dark, ThemePreference::Light][theme_choice]);
        }
        if material_changed {
            self.save_general_material(WindowMaterial::ALL[material]);
        }
        if graphics_changed {
            self.save_general(|general| general.graphics = GraphicsApi::ALL[graphics]);
        }

        let mut notify = self.snapshot.config.general.allow_notifications;
        let mut close = self.snapshot.config.general.close_after_archive_task;
        let mut startup_check = self.snapshot.config.general.check_updates;
        let mut hide_guide = self.snapshot.config.general.hide_guide_button;
        section(ui, p, "General", |ui, card| {
            card.row(
                ui,
                "Show notifications",
                "Tells you when a backup finishes or fails.",
                40.0,
                |ui| {
                    if toggle_switch(ui, p, &mut notify, true).changed() {
                        self.save_general(|general| general.allow_notifications = notify);
                    }
                },
            );
            card.row(
                ui,
                "Close after compressing or extracting",
                "Opens the folder with the result first.",
                40.0,
                |ui| {
                    if toggle_switch(ui, p, &mut close, true).changed() {
                        self.save_general(|general| general.close_after_archive_task = close);
                    }
                },
            );
            card.row(
                ui,
                "Hide the How to use button",
                "Takes the guide out of the sidebar.",
                40.0,
                |ui| {
                    if toggle_switch(ui, p, &mut hide_guide, true).changed() {
                        self.save_general(|general| general.hide_guide_button = hide_guide);
                    }
                },
            );
        });

        let newer = self.newer_version();
        let downloading = self.update_download.is_some();
        let message = match (&self.update_rx, &self.update_status) {
            _ if downloading => "Downloading the update".to_string(),
            (Some(_), _) => "Checking for updates".to_string(),
            (None, Some(Ok(status))) if status.newer => {
                format!("Version {} is available.", status.latest)
            }
            (None, Some(Ok(_))) => "You're up to date.".to_string(),
            (None, Some(Err(_))) => "Couldn't check for updates. Try again later.".to_string(),
            (None, None) => String::new(),
        };
        let checking = self.update_rx.is_some();
        let mut check = false;
        let mut release = false;
        section(ui, p, "Updates", |ui, card| {
            let label = if newer.is_some() {
                "Update now"
            } else {
                "Check now"
            };
            let width = button_width(ui, label, Some(Icon::Refresh));
            let version = format!("Version {}", env!("CARGO_PKG_VERSION"));
            card.row(ui, &version, &message, width, |ui| {
                if newer.is_some() {
                    let primary = ButtonKind::Primary;
                    release =
                        button(ui, p, label, Some(Icon::Download), primary, !downloading).clicked();
                } else {
                    let second = ButtonKind::Secondary;
                    check = button(ui, p, label, Some(Icon::Refresh), second, !checking).clicked();
                }
            });
            card.row(
                ui,
                "Check when BackItUp starts",
                "Looks for a newer version.",
                40.0,
                |ui| {
                    if toggle_switch(ui, p, &mut startup_check, true).changed() {
                        self.save_general(|general| general.check_updates = startup_check);
                    }
                },
            );
        });

        let mut data = false;
        let mut log = false;
        let mut reset = false;
        let idle = !self.is_busy();
        section(ui, p, "Data", |ui, card| {
            let width = button_width(ui, "Open", Some(Icon::External));
            let folder = self.snapshot.data_dir.to_string_lossy().to_string();
            card.row(ui, "Settings and history", &folder, width, |ui| {
                let second = ButtonKind::Secondary;
                data = button(ui, p, "Open", Some(Icon::External), second, true).clicked();
            });
            let width = button_width(ui, "View", Some(Icon::File));
            card.row(
                ui,
                "Problem log",
                "Useful when something goes wrong.",
                width,
                |ui| {
                    let second = ButtonKind::Secondary;
                    log = button(ui, p, "View", Some(Icon::File), second, true).clicked();
                },
            );
            let width = button_width(ui, "Reset", None);
            card.row(
                ui,
                "Reset settings",
                "Your files and backups stay.",
                width,
                |ui| {
                    reset = button(ui, p, "Reset", None, ButtonKind::Danger, idle).clicked();
                },
            );
        });

        if check {
            if maintenance::update_repo(&self.snapshot.config).is_none() {
                self.toast(ToastKind::Info, "Updates aren't available in this version.");
            } else {
                self.update_status = None;
                self.start_update_check(ctx);
            }
        }
        if release {
            self.start_update(ctx);
        }
        if data {
            let dir = self.snapshot.data_dir.clone();
            self.open_reporting(&dir);
        }
        if log {
            let path = maintenance::error_log_path(&self.snapshot.data_dir);
            if !path.is_file() {
                self.toast(ToastKind::Info, "No problems have been logged.");
            } else if let Err(err) = Command::new("notepad.exe").arg(&path).spawn() {
                self.toast(ToastKind::Error, format!("Couldn't open the log. {err}"));
            }
        }
        if reset {
            self.confirm = Some(ConfirmAction::ResetSettings);
        }
    }
}

/// Page tabs: the same control as a choice, sized to its labels.
fn tabs(ui: &mut Ui, p: &Palette, labels: &[&str], selected: &mut usize) {
    ui.allocate_ui(Vec2::new(128.0 * labels.len() as f32, CONTROL), |ui| {
        segmented(ui, p, labels, selected, true);
    });
    ui.add_space(8.0);
}

/// The heading that shows and hides the less common settings.
fn advanced(ui: &mut Ui, p: &Palette, open: &mut bool) {
    let label = "Advanced";
    let width = button_width(ui, label, Some(Icon::ChevronRight));
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, CONTROL), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let turn = ui
        .ctx()
        .animate_bool_with_time(response.id.with("turn"), *open, 0.16);
    let color = if response.hovered() {
        p.text
    } else {
        p.text_muted
    };
    let center = egui::pos2(rect.left() + 6.0, rect.center().y);
    let angle = turn * std::f32::consts::FRAC_PI_2;
    let turned = |x: f32, y: f32| {
        center
            + Vec2::new(
                x * angle.cos() - y * angle.sin(),
                x * angle.sin() + y * angle.cos(),
            )
    };
    ui.painter().add(egui::Shape::line(
        vec![turned(-2.0, -4.0), turned(2.0, 0.0), turned(-2.0, 4.0)],
        Stroke::new(1.4_f32, color),
    ));
    ui.painter().text(
        egui::pos2(rect.left() + 20.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::semibold(13.0),
        color,
    );
    if response.clicked() {
        *open = !*open;
    }
    ui.add_space(8.0);
}

/// Program and arguments side by side.
fn hook_fields(ui: &mut Ui, p: &Palette, hook: &mut HookConfig) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let room = ui.available_width() - 8.0;
        let program = (room * 0.6).floor();
        text_input(ui, p, &mut hook.program, "Program", program, false);
        text_input(ui, p, &mut hook.args, "Options", room - program, false);
    });
}

#[allow(clippy::too_many_arguments)]
fn destination_actions(
    ui: &mut Ui,
    p: &Palette,
    card: &mut Card,
    title: &str,
    idle: bool,
    id: &'static str,
    copy: &mut Option<&'static str>,
    disconnect: &mut Option<&'static str>,
) {
    let width = button_width(ui, "Copy now", Some(Icon::Upload))
        + button_width(ui, "Disconnect", None)
        + 8.0;
    card.item(
        ui,
        (Icon::Check, p.success),
        title,
        "",
        p.text_muted,
        width,
        |ui| {
            if button(ui, p, "Disconnect", None, ButtonKind::Danger, idle).clicked() {
                *disconnect = Some(id);
            }
            let second = ButtonKind::Secondary;
            if button(ui, p, "Copy now", Some(Icon::Upload), second, idle).clicked() {
                *copy = Some(id);
            }
        },
    );
}

/// How the copy there compares with the backup here.
fn copy_status(
    ui: &mut Ui,
    p: &Palette,
    card: &mut Card,
    states: &[(String, backitup_service::CopyState)],
    id: &'static str,
    idle: bool,
    replace: &mut Option<&'static str>,
) {
    use backitup_service::CopyState;
    match states
        .iter()
        .find(|(known, _)| known == id)
        .map(|(_, state)| state)
    {
        Some(CopyState::Conflict(why)) => {
            let width = button_width(ui, "Replace it", None);
            card.row(ui, "Not copied", why, width, |ui| {
                if button(ui, p, "Replace it", None, ButtonKind::Danger, idle).clicked() {
                    *replace = Some(id);
                }
            });
        }
        Some(state) => {
            let (title, hint) = match state {
                CopyState::UpToDate => ("Up to date", "It has the latest backup."),
                CopyState::Behind => ("Behind", "The latest backup is not there yet."),
                _ => (
                    "Nothing there yet",
                    "The first copy sends the whole backup.",
                ),
            };
            card.row(ui, title, hint, 0.0, |_| {});
        }
        None => {}
    }
}

/// What each destination can be told, the same for all of them.
fn copy_options(
    ui: &mut Ui,
    p: &Palette,
    card: &mut Card,
    upload: &mut UploadConfig,
    id: &str,
    idle: bool,
) {
    let mut on = upload.copies_to(id);
    card.row(
        ui,
        "Copy automatically",
        "After every backup.",
        40.0,
        |ui| {
            if toggle_switch(ui, p, &mut on, idle).changed() {
                upload.set_copy(id, on);
            }
        },
    );
}

fn picked_items(
    ui: &mut Ui,
    p: &Palette,
    card: &mut Card,
    items: &[PathBuf],
    probe: &mut Probe,
    hint: &str,
    remove: &mut Option<PathBuf>,
) {
    if items.is_empty() {
        card.block(ui, |ui| {
            ui.label(
                RichText::new(hint)
                    .font(theme::regular(12.0))
                    .color(p.text_muted),
            );
        });
    }
    for item in items {
        let full = item.to_string_lossy();
        let icon = if probe.state(item) == Some(PathState::Folder) {
            Icon::Folder
        } else {
            Icon::File
        };
        card.item(
            ui,
            (icon, p.text_muted),
            &file_name_of(&full),
            &full,
            p.text_faint,
            CONTROL,
            |ui| {
                if icon_button(ui, p, Icon::X, "Remove", true).clicked() {
                    *remove = Some(item.clone());
                }
            },
        );
    }
}

fn run_state(p: &Palette, status: RunStatus) -> (Color32, Icon, &'static str) {
    match status {
        RunStatus::Success => (p.success, Icon::Check, "Succeeded"),
        RunStatus::Failed => (p.danger, Icon::Alert, "Failed"),
        RunStatus::Cancelled => (p.warning, Icon::X, "Cancelled"),
        RunStatus::Running => (p.accent, Icon::Clock, "Running"),
        RunStatus::Interrupted => (p.warning, Icon::Alert, "Interrupted"),
    }
}

/// One backup in a list, with "Show" when its file is still known.
fn run_item(
    ui: &mut Ui,
    p: &Palette,
    card: &mut Card,
    run: &backitup_store::BackupRun,
    plan: Option<String>,
    open: &mut Option<i64>,
    restore: &mut Option<(PathBuf, i64)>,
) {
    let (color, icon, word) = run_state(p, run.status);
    let file = run
        .archive_path
        .as_deref()
        .filter(|_| run.status == RunStatus::Success)
        .map(PathBuf::from);
    let detail = match run.status {
        RunStatus::Success => {
            let mut detail = format!(
                "{}  ·  {}  ·  {}",
                plural(run.total_files as usize, "file"),
                size_or_unchanged(run.archive_bytes),
                format_duration(Duration::from_millis(run.duration_ms))
            );
            // With a list to open, the button carries the count instead.
            if run.skipped_files_count > 0 && run.skipped.is_empty() {
                detail.push_str(&format!("  ·  {} skipped", run.skipped_files_count));
            }
            detail
        }
        _ => run
            .error
            .as_deref()
            .map(friendly)
            .unwrap_or_else(|| word.to_string()),
    };
    let detail = match plan {
        Some(plan) => format!("{plan}  ·  {detail}"),
        None => detail,
    };
    let detail_color = if run.status == RunStatus::Failed {
        p.danger
    } else {
        p.text_muted
    };
    let skipped = (!run.skipped.is_empty()).then(|| format!("{} skipped", run.skipped_files_count));
    let expanded = skipped.is_some() && *open == Some(run.id);
    let mut width = if file.is_some() {
        button_width(ui, "Restore", None)
    } else {
        0.0
    };
    if let Some(label) = &skipped {
        width += button_width(ui, label, None) + 8.0;
    }
    card.item(
        ui,
        (icon, color),
        &time_short(run.started_at),
        &detail,
        detail_color,
        width,
        |ui| {
            if let Some(file) = file {
                if button(ui, p, "Restore", None, ButtonKind::Quiet, true).clicked() {
                    // The date this run made, or stood at.
                    let done = run.started_at + run.duration_ms as i64 + 1000;
                    *restore = Some((file, done));
                }
            }
            if let Some(label) = &skipped {
                let kind = if expanded {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Quiet
                };
                if button(ui, p, label, None, kind, true).clicked() {
                    *open = (!expanded).then_some(run.id);
                }
            }
        },
    );
    if !run.freed.is_empty() {
        freed_note(ui, p, card, "backup", &run.freed);
    }
    if expanded {
        card.block(ui, |ui| skipped_list(ui, p, run));
    }
}

/// Say what was deleted so that a new backup or copy would fit.
fn freed_note(ui: &mut Ui, p: &Palette, card: &mut Card, what: &str, names: &[String]) {
    let old = match names.len() {
        1 => format!("an old {what}"),
        count => format!(
            "{count} old {}",
            if what == "copy" { "copies" } else { "backups" }
        ),
    };
    let text = format!("Deleted {old} to make room: {}", names.join(", "));
    card.more(ui, |ui| {
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(theme::tint(p.warning, 20))
            .corner_radius(egui::CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_top(|ui| {
                    let size = egui::Vec2::splat(14.0);
                    let (at, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                    paint_icon(ui.painter(), Icon::Info, at, p.warning);
                    let text = egui::RichText::new(text)
                        .font(theme::regular(12.0))
                        .color(p.text);
                    ui.add(egui::Label::new(text).wrap());
                });
            });
    });
}

/// What a backup left out, and why.
fn skipped_list(ui: &mut Ui, p: &Palette, run: &backitup_store::BackupRun) {
    let line = |ui: &mut Ui, text: &str, color| {
        let text = egui::RichText::new(text)
            .font(theme::regular(12.0))
            .color(color);
        ui.add(egui::Label::new(text).truncate())
    };
    egui::ScrollArea::vertical()
        .id_salt(("skipped", run.id))
        .max_height(232.0)
        .auto_shrink([false, true])
        .show_rows(ui, 38.0, run.skipped.len(), |ui, rows| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for item in &run.skipped[rows] {
                ui.allocate_ui(Vec2::new(ui.available_width(), 38.0), |ui| {
                    ui.set_min_height(38.0);
                    line(ui, &item.path, p.text).on_hover_text(&item.path);
                    line(ui, &skip_reason(&item.reason), p.text_muted);
                });
            }
        });
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if button(ui, p, "Copy list", None, ButtonKind::Secondary, true).clicked() {
            let text = run
                .skipped
                .iter()
                .map(|item| format!("{}\t{}", item.path, skip_reason(&item.reason)))
                .collect::<Vec<_>>()
                .join("\n");
            ui.ctx().copy_text(text);
        }
        let left = run
            .skipped_files_count
            .saturating_sub(run.skipped.len() as u64);
        if left > 0 {
            ui.add_space(8.0);
            line(ui, &format!("and {left} more not listed"), p.text_muted);
        }
    });
}

const JOB_SIZE: Vec2 = Vec2::new(408.0, 176.0);
const JOB_MARGIN: i8 = 24;

/// What was pressed in the progress window.
#[derive(Default)]
struct JobActions {
    pause: bool,
    cancel: bool,
    /// Put the window away while the job runs on.
    hide: bool,
    done: bool,
    show: Option<PathBuf>,
    open: Option<PathBuf>,
}

/// A question with its two answers. `Some(true)` for yes.
fn confirm_body(ui: &mut Ui, p: &Palette, title: &str, message: &str, yes: &str) -> Option<bool> {
    ui.set_width(360.0);
    ui.spacing_mut().item_spacing.y = 8.0;
    ui.label(
        RichText::new(title)
            .font(theme::semibold(16.0))
            .color(p.text),
    );
    ui.add(
        egui::Label::new(
            RichText::new(message)
                .font(theme::regular(13.0))
                .color(p.text_muted),
        )
        .wrap(),
    );
    ui.add_space(8.0);
    let mut answer = None;
    right_panel(ui, CONTROL, Align::Center, |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if button(ui, p, yes, None, ButtonKind::Danger, true).clicked() {
            answer = Some(true);
        }
        if button(ui, p, "Cancel", None, ButtonKind::Secondary, true).clicked() {
            answer = Some(false);
        }
    });
    answer
}

/// A window button in our own title bar, counted from the right.
fn caption_button(
    ui: &mut Ui,
    bar: Rect,
    index: f32,
    name: &str,
    hover_fill: Color32,
) -> (egui::Pos2, egui::Response) {
    let area = Rect::from_min_size(
        egui::pos2(bar.right() - 46.0 * (index + 1.0), bar.top()),
        Vec2::new(46.0, bar.height()),
    );
    let response = ui.interact(area, Id::new(("backitup-caption", name)), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.12);
    ui.painter().rect_filled(
        area,
        CornerRadius::ZERO,
        lerp_color(Color32::TRANSPARENT, hover_fill, t),
    );
    (area.center(), response)
}

/// The main window's title bar, for the smaller windows. True to close.
fn job_titlebar(ui: &mut Ui, p: &Palette, logo: egui::TextureId) -> bool {
    let (bar, drag) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), TITLEBAR),
        Sense::click_and_drag(),
    );
    let (at, close) = caption_button(ui, bar, 0.0, "close", Color32::from_rgb(196, 43, 28));
    let close_color = if close.hovered() {
        Color32::WHITE
    } else {
        p.text_muted
    };
    let (min_at, minimize) = caption_button(ui, bar, 1.0, "minimize", p.surface_hover);
    let painter = ui.painter();
    paint_icon(
        painter,
        Icon::X,
        Rect::from_center_size(at, Vec2::splat(15.0)),
        close_color,
    );
    painter.line_segment(
        [min_at + Vec2::new(-5.0, 0.0), min_at + Vec2::new(5.0, 0.0)],
        Stroke::new(1.0_f32, p.text_muted),
    );
    let mark = Rect::from_min_size(
        egui::pos2(bar.left() + JOB_MARGIN as f32, bar.center().y - 8.0),
        Vec2::splat(16.0),
    );
    painter.image(
        logo,
        mark,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    painter.text(
        egui::pos2(mark.right() + 8.0, bar.center().y),
        Align2::LEFT_CENTER,
        "BackItUp",
        theme::medium(12.5),
        p.text,
    );
    if minimize.clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    } else if drag.drag_started_by(PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    close.clicked()
}

/// The surface under a smaller window's title bar.
fn paint_sheet(ui: &mut Ui, p: &Palette) {
    let sheet = ui.available_rect_before_wrap();
    ui.painter().rect_filled(sheet, CornerRadius::ZERO, p.panel);
    ui.painter().line_segment(
        [sheet.left_top(), sheet.right_top()],
        Stroke::new(1.0_f32, p.border),
    );
}

fn job_body(
    ui: &mut Ui,
    p: &Palette,
    running: &Option<Running>,
    finished: &Option<Finished>,
    actions: &mut JobActions,
) {
    let (rect, _) = ui.allocate_exact_size(JOB_SIZE, Sense::hover());
    let buttons = Rect::from_min_max(egui::pos2(rect.left(), rect.bottom() - CONTROL), rect.max);
    let mut row = ui.new_child(
        UiBuilder::new()
            .max_rect(buttons)
            .layout(Layout::right_to_left(Align::Center)),
    );
    row.spacing_mut().item_spacing.x = 8.0;
    let kind = ButtonKind::Secondary;
    if let Some(job) = running {
        paint_running(ui, p, rect, job);
        actions.cancel |= button(&mut row, p, "Cancel", None, kind, true).clicked();
        if job.can_pause {
            let (label, icon) = if job.paused {
                ("Resume", Icon::Play)
            } else {
                ("Pause", Icon::Pause)
            };
            actions.pause |= button(&mut row, p, label, Some(icon), kind, true).clicked();
        }
    } else if let Some(finished) = finished {
        paint_finished(ui, p, rect, finished);
        actions.done |= button(&mut row, p, "Done", None, ButtonKind::Primary, true).clicked();
        if let Some(file) = &finished.file {
            if button(&mut row, p, "Show file", None, kind, true).clicked() {
                actions.show = Some(file.clone());
            }
        }
        if let Some(folder) = &finished.folder {
            if button(&mut row, p, "Open folder", None, kind, true).clicked() {
                actions.open = Some(folder.clone());
            }
        }
    }
}

/// What the progress screen says about the running job.
struct Running {
    title: String,
    file: String,
    fraction: Option<f32>,
    /// Two rows of two facts: amount and speed, files and time left.
    facts: [(String, String); 2],
    paused: bool,
    can_pause: bool,
}

fn time_left(done: u64, total: u64, elapsed: Duration) -> String {
    if done == 0 || total <= done || elapsed.as_secs_f64() < 1.0 {
        return String::new();
    }
    let seconds = elapsed.as_secs_f64() * (total - done) as f64 / done as f64;
    if seconds < 60.0 {
        "Less than a minute left".into()
    } else if seconds < 3600.0 {
        format!("About {} min left", (seconds / 60.0).ceil())
    } else {
        format!("About {:.1} hours left", seconds / 3600.0)
    }
}

impl BackitupApp {
    /// What the tray icon says when pointed at.
    pub(super) fn status_line(&self) -> String {
        match self.active_job.as_ref().and_then(describe_job) {
            Some(job) => match job.fraction {
                Some(share) => format!("BackItUp: {} {:.0}%", job.title, share * 100.0),
                None => format!("BackItUp: {}", job.title),
            },
            None => "BackItUp".into(),
        }
    }
}

/// None for jobs that need no progress screen.
fn describe_job(job: &ActiveJob) -> Option<Running> {
    let amount = |done: u64, total: u64| {
        if total == 0 {
            String::new()
        } else {
            format!("{} of {}", format_bytes(done), format_bytes(total))
        }
    };
    let count = |done: u64, total: u64| {
        if total == 0 {
            String::new()
        } else {
            format!("{done} of {total} files")
        }
    };
    let share =
        |done: u64, total: u64| (total > 0).then(|| (done as f32 / total as f32).clamp(0.0, 1.0));
    let mut running = Running {
        title: String::new(),
        file: "Getting ready".into(),
        fraction: None,
        facts: Default::default(),
        paused: job.paused,
        can_pause: matches!(
            job.kind,
            ActiveJobKind::Backup | ActiveJobKind::Compress | ActiveJobKind::Extract
        ) && job.upload.is_none(),
    };
    running.title = match &job.kind {
        ActiveJobKind::Backup => "Backing up".into(),
        ActiveJobKind::Compress => "Compressing".into(),
        ActiveJobKind::Extract => "Extracting".into(),
        ActiveJobKind::Verify => "Checking the backup".into(),
        ActiveJobKind::Rewrite => "Rewriting the backup".into(),
        ActiveJobKind::Upload { connector_id } => {
            format!("Copying to {}", connector_name(connector_id))
        }
        ActiveJobKind::Connect { .. } | ActiveJobKind::Schedule => return None,
    };
    if let Some(upload) = &job.upload {
        let id = job.upload_connector.as_deref().unwrap_or_default();
        if !id.is_empty() {
            running.title = format!("Copying to {}", connector_name(id));
        }
        running.fraction = Some(upload.fraction());
        running.file = upload.current_file.clone().unwrap_or_default();
        running.facts[0].0 = amount(upload.bytes_done, upload.bytes_total);
    } else if let Some(backup) = &job.backup {
        running.file = backup.current_file.clone().unwrap_or_default();
        if backup.phase == BackupPhase::Scanning {
            running.title = "Looking through your files".into();
            running.facts[0].0 = format!("{} found", plural(backup.files_done as usize, "file"));
        } else {
            running.fraction = Some(backup.fraction());
            running.facts = [
                (
                    amount(backup.bytes_done, backup.bytes_total),
                    format_speed(backup.speed_bytes_per_sec),
                ),
                (
                    count(backup.files_done, backup.files_total),
                    time_left(backup.bytes_done, backup.bytes_total, backup.elapsed),
                ),
            ];
        }
    } else if let Some(extract) = &job.extract {
        running.file = extract.current_file.clone().unwrap_or_default();
        running.fraction = share(extract.bytes_done, extract.bytes_total)
            .or_else(|| share(extract.files_done, extract.files_total));
        running.facts = [
            (
                amount(extract.bytes_done, extract.bytes_total),
                String::new(),
            ),
            (
                count(extract.files_done, extract.files_total),
                time_left(extract.bytes_done, extract.bytes_total, extract.elapsed),
            ),
        ];
    } else if let Some(verify) = &job.verify {
        running.file = verify.current_file.clone().unwrap_or_default();
        running.fraction = share(verify.bytes_done, verify.bytes_total)
            .or_else(|| share(verify.entries_done, verify.entries_total));
        running.facts = [
            (amount(verify.bytes_done, verify.bytes_total), String::new()),
            (
                count(verify.entries_done, verify.entries_total),
                time_left(verify.bytes_done, verify.bytes_total, verify.elapsed),
            ),
        ];
    }
    if running.paused {
        running.title = "Paused".into();
        running.facts[0].1.clear();
        running.facts[1].1.clear();
    }
    Some(running)
}

/// Text on one line, cut short to fit. Returns its height.
fn line_at(
    ui: &Ui,
    at: egui::Pos2,
    width: f32,
    text: &str,
    font: egui::FontId,
    color: Color32,
    rows: usize,
) {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, color, width);
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = rows == 1;
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(at, galley, color);
}

fn paint_running(ui: &mut Ui, p: &Palette, rect: Rect, job: &Running) {
    let top = rect.top();
    line_at(
        ui,
        rect.left_top(),
        300.0,
        &job.title,
        theme::semibold(16.0),
        p.text,
        1,
    );
    if let Some(fraction) = job.fraction {
        ui.painter().text(
            egui::pos2(rect.right(), top),
            Align2::RIGHT_TOP,
            format!("{:.0}%", fraction * 100.0),
            theme::semibold(16.0),
            p.accent,
        );
    }
    // Keep the end of a long path: the file name is the interesting part.
    let length = job.file.chars().count();
    let file = if length > 56 {
        let tail: String = job.file.chars().skip(length - 54).collect();
        format!("…{tail}")
    } else {
        job.file.clone()
    };
    let at = egui::pos2(rect.left(), top + 28.0);
    line_at(
        ui,
        at,
        rect.width(),
        &file,
        theme::regular(12.0),
        p.text_muted,
        1,
    );
    let mut bar = ui.new_child(UiBuilder::new().max_rect(Rect::from_min_size(
        egui::pos2(rect.left(), top + 56.0),
        Vec2::new(rect.width(), 4.0),
    )));
    let color = if job.paused { p.warning } else { p.accent };
    progress_bar(&mut bar, p, job.fraction, color);
    for (index, (left, right)) in job.facts.iter().enumerate() {
        let y = top + 74.0 + index as f32 * 20.0;
        ui.painter().text(
            egui::pos2(rect.left(), y),
            Align2::LEFT_TOP,
            left,
            theme::regular(12.0),
            p.text,
        );
        ui.painter().text(
            egui::pos2(rect.right(), y),
            Align2::RIGHT_TOP,
            right,
            theme::regular(12.0),
            p.text_muted,
        );
    }
}

fn paint_finished(ui: &mut Ui, p: &Palette, rect: Rect, finished: &Finished) {
    let (color, icon, _) = run_state(p, finished.state);
    paint_icon(
        ui.painter(),
        icon,
        Rect::from_min_size(rect.left_top(), Vec2::splat(24.0)),
        color,
    );
    let title = egui::pos2(rect.left(), rect.top() + 40.0);
    line_at(
        ui,
        title,
        rect.width(),
        &finished.title,
        theme::semibold(16.0),
        p.text,
        1,
    );
    let detail = egui::pos2(rect.left(), rect.top() + 68.0);
    line_at(
        ui,
        detail,
        rect.width(),
        &finished.detail,
        theme::regular(13.0),
        p.text_muted,
        3,
    );
}

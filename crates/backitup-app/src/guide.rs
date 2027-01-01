//! The first-run guide: a small card that walks through the real screens.

use super::*;
use crate::widgets::{button, ButtonKind};

/// Where each step takes the reader, and what it says there.
pub(super) const STEPS: [(Page, &str, &str); 5] = [
    (
        Page::Files,
        "Pick what to keep safe",
        "Press Add folder and choose your photos or documents.",
    ),
    (
        Page::Backup,
        "Say where the backup goes",
        "Choose a folder, best on another drive. Turn on Back up every day and you won't have to remember.",
    ),
    (
        Page::Destinations,
        "Keep a second copy",
        "If this PC breaks, a copy somewhere else saves your files. You can do this later.",
    ),
    (
        Page::Home,
        "Press Back up now",
        "A green tick means your files are safe.",
    ),
    (
        Page::Restore,
        "Getting files back",
        "Open your backup, pick a date and the files, and choose where they go.",
    ),
];

impl BackitupApp {
    pub(super) fn start_guide(&mut self) {
        self.guide_step = Some(0);
        self.page = STEPS[0].0;
    }

    /// Close the guide and don't open it by itself again.
    fn end_guide(&mut self) {
        self.guide_step = None;
        self.save_general(|general| general.guide_seen = true);
    }

    pub(super) fn show_guide(&mut self, ctx: &Context, p: &Palette) {
        let Some(step) = self.guide_step else {
            return;
        };
        // A question or a running job has the reader's attention already.
        if self.confirm.is_some() {
            return;
        }
        let (_, title, text) = STEPS[step];
        let last = step + 1 == STEPS.len();
        let mut go = None;
        let mut close = false;
        egui::Area::new(Id::new("backitup-guide"))
            .order(Order::Foreground)
            .anchor(Align2::RIGHT_BOTTOM, Vec2::splat(-24.0))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.popup)
                    .stroke(Stroke::new(1.0_f32, p.accent))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::same(20))
                    .shadow(p.shadow)
                    .show(ui, |ui| {
                        ui.set_width(320.0);
                        ui.label(
                            egui::RichText::new(format!("Step {} of {}", step + 1, STEPS.len()))
                                .font(theme::medium(12.0))
                                .color(p.text_muted),
                        );
                        ui.label(
                            egui::RichText::new(title)
                                .font(theme::semibold(16.0))
                                .color(p.text),
                        );
                        ui.add(
                            egui::Label::new(egui::RichText::new(text).color(p.text_muted)).wrap(),
                        );
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let next = if last { "Done" } else { "Next" };
                            if button(ui, p, next, None, ButtonKind::Primary, true).clicked() {
                                if last {
                                    close = true;
                                } else {
                                    go = Some(step + 1);
                                }
                            }
                            if step > 0
                                && button(ui, p, "Back", None, ButtonKind::Secondary, true)
                                    .clicked()
                            {
                                go = Some(step - 1);
                            }
                            if !last
                                && button(ui, p, "Skip", None, ButtonKind::Quiet, true).clicked()
                            {
                                close = true;
                            }
                        });
                    });
            });
        if let Some(step) = go {
            self.guide_step = Some(step);
            self.page = STEPS[step].0;
        }
        if close {
            self.end_guide();
        }
    }
}

//! Several backup plans: choosing one, and managing the list on Home.

use super::*;
use crate::widgets::{button, button_width, input_with_button, section, ButtonKind};

/// What a plan's row on Home asked for.
enum Choice {
    Open(i64),
    Rename(i64, String),
    Duplicate(i64, String),
    Delete(i64, String),
    Save,
    Cancel,
}

/// The name to show beside something a plan made, when there is more than one
/// plan to tell apart.
pub(super) fn label(plans: &[backitup_service::Plan], id: i64) -> Option<String> {
    if plans.len() < 2 {
        return None;
    }
    let found = plans.iter().find(|plan| plan.id == id);
    Some(found.map_or_else(|| "Deleted plan".to_string(), |plan| plan.name.clone()))
}

impl BackitupApp {
    /// Show and edit another plan.
    pub(super) fn select_plan(&mut self, id: i64) {
        if id == self.snapshot.plan {
            return;
        }
        // What was typed belongs to the plan it was typed for.
        if !self.flush_drafts() {
            self.toast(ToastKind::Error, "Fix what is not saved first.");
            return;
        }
        let service = match self.service.for_plan(id) {
            Ok(service) => service,
            Err(err) => return self.toast(ToastKind::Error, err.to_string()),
        };
        self.service = service;
        if let Err(err) = self.reload() {
            return self.toast(ToastKind::Error, err);
        }
        self.load_backup_draft();
        self.upload_draft = self.snapshot.config.upload.clone();
        self.sync_schedule_draft();
        self.save_attempt = None;
        self.save_error = None;
        self.sizes = Default::default();
        self.editing_exclusion = None;
        self.new_exclusion_draft.clear();
    }

    /// Add a plan, empty or as a copy, and show it.
    fn add_plan(&mut self, name: &str, copy_of: Option<i64>) {
        if !self.flush_drafts() {
            return self.toast(ToastKind::Error, "Fix what is not saved first.");
        }
        match self.service.create_plan(name, copy_of) {
            Ok(id) => {
                if let Err(err) = self.reload() {
                    return self.toast(ToastKind::Error, err);
                }
                self.select_plan(id);
            }
            Err(err) => self.toast(ToastKind::Error, err.to_string()),
        }
    }

    pub(super) fn delete_plan(&mut self, id: i64) {
        // Move off the plan first, so nothing is left pointing at it.
        if id == self.snapshot.plan {
            // It is going, so what was typed for it goes too. Left in place it
            // could stop the move, or be saved into another plan.
            self.load_backup_draft();
            self.upload_draft = self.snapshot.config.upload.clone();
            self.sync_schedule_draft();
            self.save_error = None;
            let other = self.snapshot.plans.iter().find(|plan| plan.id != id);
            if let Some(other) = other.map(|plan| plan.id) {
                self.select_plan(other);
            }
            if self.snapshot.plan == id {
                return;
            }
        }
        if std::mem::take(&mut self.delete_backup_too) {
            let removed = self
                .service
                .for_plan(id)
                .and_then(|theirs| theirs.delete_backup_file());
            if let Err(err) = removed {
                self.toast(
                    ToastKind::Error,
                    format!("Couldn't delete its backup: {err}"),
                );
            }
        }
        if let Err(err) = self.service.delete_plan(id) {
            self.toast(ToastKind::Error, err.to_string());
        }
        if let Err(err) = self.reload() {
            self.toast(ToastKind::Error, err);
        }
    }

    /// The row of plans above pages whose settings belong to one of them.
    pub(super) fn plan_switcher(&mut self, ui: &mut Ui, p: &Palette) {
        if self.snapshot.plans.len() < 2 {
            return;
        }
        let mut chosen = None;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(8.0);
            for plan in &self.snapshot.plans {
                let kind = if plan.id == self.snapshot.plan {
                    ButtonKind::Secondary
                } else {
                    ButtonKind::Quiet
                };
                if button(ui, p, &plan.name, None, kind, true).clicked() {
                    chosen = Some(plan.id);
                }
            }
        });
        ui.add_space(16.0);
        if let Some(id) = chosen {
            self.select_plan(id);
        }
    }

    /// Every plan, with what can be done to it.
    pub(super) fn plans_section(&mut self, ui: &mut Ui, p: &Palette) {
        let plans = self.snapshot.plans.clone();
        let selected = self.snapshot.plan;
        let busy = self.is_busy();
        let several = plans.len() > 1;
        let mut choice = None;
        section(ui, p, "Plans", |ui, card| {
            for plan in &plans {
                if let Some((id, name)) = &mut self.renaming_plan {
                    if *id == plan.id {
                        card.field(ui, "Name", "What this plan is for.", |ui| {
                            let (field, save) = input_with_button(
                                ui,
                                p,
                                name,
                                "Plan name",
                                "Save",
                                Icon::Check,
                                true,
                            );
                            let entered = field.lost_focus()
                                && ui.input(|input| input.key_pressed(egui::Key::Enter));
                            if save || entered {
                                choice = Some(Choice::Save);
                            } else if ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                                choice = Some(Choice::Cancel);
                            }
                        });
                        continue;
                    }
                }
                let shown = several && plan.id == selected;
                let detail = if shown {
                    "Shown on Files, Backup and Destinations"
                } else if several {
                    "Press Open to see and change it"
                } else {
                    "Add another to back up other files on their own schedule"
                };
                let mut labels = vec!["Rename", "Duplicate"];
                if several {
                    labels.push("Delete");
                    if !shown {
                        labels.insert(0, "Open");
                    }
                }
                let width = labels
                    .iter()
                    .map(|label| button_width(ui, label, None) + 8.0)
                    .sum::<f32>();
                let color = if shown { p.accent } else { p.text_muted };
                card.item(
                    ui,
                    (Icon::Shield, color),
                    &plan.name,
                    detail,
                    p.text_muted,
                    width,
                    |ui| {
                        // Laid out from the right, so the last goes first.
                        for label in labels.iter().rev() {
                            let kind = if *label == "Open" {
                                ButtonKind::Secondary
                            } else {
                                ButtonKind::Quiet
                            };
                            let enabled = *label != "Delete" || !busy;
                            if button(ui, p, label, None, kind, enabled).clicked() {
                                let name = plan.name.clone();
                                choice = Some(match *label {
                                    "Open" => Choice::Open(plan.id),
                                    "Rename" => Choice::Rename(plan.id, name),
                                    "Duplicate" => Choice::Duplicate(plan.id, name),
                                    _ => Choice::Delete(plan.id, name),
                                });
                            }
                        }
                    },
                );
            }
            let width = button_width(ui, "New plan", Some(Icon::Plus));
            card.row(ui, "Another plan", "Starts empty.", width, |ui| {
                let second = ButtonKind::Secondary;
                if button(ui, p, "New plan", Some(Icon::Plus), second, true).clicked() {
                    choice = Some(Choice::Open(0));
                }
            });
        });
        match choice {
            None => {}
            Some(Choice::Open(0)) => {
                // The first number not already in use, so no two look alike.
                let name = (plans.len() + 1..)
                    .map(|number| format!("Plan {number}"))
                    .find(|name| plans.iter().all(|plan| plan.name != *name))
                    .unwrap_or_default();
                self.add_plan(&name, None);
            }
            Some(Choice::Open(id)) => self.select_plan(id),
            Some(Choice::Rename(id, name)) => self.renaming_plan = Some((id, name)),
            Some(Choice::Duplicate(id, name)) => {
                let name: String = name.chars().take(35).collect();
                self.add_plan(&format!("{name} copy"), Some(id));
            }
            Some(Choice::Delete(id, name)) => {
                self.delete_backup_too = false;
                self.confirm = Some(ConfirmAction::DeletePlan { id, name });
            }
            Some(Choice::Save) => {
                if let Some((id, name)) = self.renaming_plan.clone() {
                    match self.service.rename_plan(id, &name) {
                        Ok(()) => {
                            self.renaming_plan = None;
                            if let Err(err) = self.reload() {
                                self.toast(ToastKind::Error, err);
                            }
                        }
                        Err(err) => self.toast(ToastKind::Error, err.to_string()),
                    }
                }
            }
            Some(Choice::Cancel) => self.renaming_plan = None,
        }
    }
}

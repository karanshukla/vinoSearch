use vino_ui::eframe::egui;

use crate::window::{
    AppPicker, Column, DEFAULT_CODE_MIN_SCORE, DEFAULT_IMAGE_MIN_SCORE, DEFAULT_MEDIA_MIN_SCORE,
    DEFAULT_TEXT_MIN_SCORE, Row, SettingsWindow, app_picker, apps, score_row, widgets,
};

impl SettingsWindow {
    /// How results open and rank, and how close one must be to show.
    pub(in crate::window) fn search(&mut self, ui: &mut egui::Ui) {
        if self.config_broken.is_some() {
            ui.add_space(10.0);
            self.config_broken_banner(ui);
            return;
        }
        let [changed, _] = widgets::columns(ui, |ui, column| match column {
            Column::Left => self.opening_and_ranking(ui),
            Column::Right => {
                self.match_threshold(ui);
                false
            }
        });
        if changed {
            self.save_config();
        }
    }

    fn opening_and_ranking(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        widgets::group_label(ui, "Opening results");
        let editors = self.editors.get_or_insert_with(apps::editors).clone();
        let players = self.players.get_or_insert_with(apps::players).clone();
        widgets::group(ui, |ui| {
            changed |= app_picker(
                ui,
                &AppPicker {
                    label: "Editor",
                    help: "Opens text results at the matching line.",
                    command_help: "Use {file} and {line} placeholders.",
                    hint: "foot -e nvim +{line} {file}",
                    apps: &editors,
                },
                &mut self.config.editor,
                &mut self.editor,
                &mut self.custom_editor,
            );
            changed |= app_picker(
                ui,
                &AppPicker {
                    label: "Player",
                    help: "Plays media from the matching timestamp.",
                    command_help: "Use {file} and {seconds} placeholders.",
                    hint: "mpv --start={seconds} {file}",
                    apps: &players,
                },
                &mut self.config.player,
                &mut self.player,
                &mut self.custom_player,
            );
        });

        widgets::group_label(ui, "Ranking");
        widgets::group(ui, |ui| {
            Row::new("Opened files first")
                .help("Lists files you opened from results higher. Off forgets them.")
                .show(ui, |ui, _| {
                    let mut on = self.config.rank_opened();
                    if widgets::switch(ui, &mut on, "Opened files first").changed() {
                        self.config.rank_opened = (!on).then_some(false);
                        changed = true;
                    }
                });
        });
        changed
    }

    fn match_threshold(&mut self, ui: &mut egui::Ui) {
        widgets::group_label(ui, "Match threshold");
        widgets::group(ui, |ui| {
            let text = self.config.formats.text.min_score;
            if let Some(v) = score_row(ui, "Text", text, DEFAULT_TEXT_MIN_SCORE, 0.45..=0.85) {
                self.config.formats.text.min_score = v;
                self.idle_dirty = true;
            }
            let image = self.config.formats.images.min_score;
            if let Some(v) = score_row(ui, "Images", image, DEFAULT_IMAGE_MIN_SCORE, 0.45..=0.75) {
                self.config.formats.images.min_score = v;
                self.idle_dirty = true;
            }
            let code = self.config.formats.code.min_score;
            if let Some(v) = score_row(ui, "Code", code, DEFAULT_CODE_MIN_SCORE, 0.45..=0.85) {
                self.config.formats.code.min_score = v;
                self.idle_dirty = true;
            }
            let media = self.config.formats.media.min_score;
            if let Some(v) = score_row(ui, "Media", media, DEFAULT_MEDIA_MIN_SCORE, 0.45..=0.80) {
                self.config.formats.media.min_score = v;
                self.idle_dirty = true;
            }
        });
    }
}

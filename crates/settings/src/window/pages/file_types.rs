use vino_ui::eframe::egui;

use crate::window::{
    Button, ChipKind, Column, DEFAULT_IMAGE_EXTENSIONS, DEFAULT_MEDIA_MAX_MINUTES, Icon, Request,
    Row, SettingsWindow, Status, Tone, a11y, count, fetch_progress, icons, theme, widgets,
};

impl SettingsWindow {
    /// Which kinds of file get indexed, each kind's own settings under its switch.
    pub(in crate::window) fn file_types(
        &mut self,
        ui: &mut egui::Ui,
        status: Option<&Result<Status, String>>,
    ) {
        if self.config_broken.is_some() {
            ui.add_space(10.0);
            self.config_broken_banner(ui);
            return;
        }
        let s = status.and_then(|status| status.as_ref().ok());
        let [left, right] = widgets::columns(ui, |ui, column| match column {
            Column::Left => self.text_and_documents(ui, s),
            Column::Right => self.images(ui, s) | self.media(ui, s),
        });
        if left | right {
            self.save_config();
        }
    }

    fn text_and_documents(&mut self, ui: &mut egui::Ui, s: Option<&Status>) -> bool {
        let mut changed = false;
        widgets::group_label(ui, "Text and documents");
        widgets::group(ui, |ui| {
            Row::new("Text")
                .help("Plain text, Markdown, and HTML files.")
                .show(ui, |ui, _| {
                    widgets::chip(ui, ChipKind::Neutral, "Always on");
                    if let Some(s) = s
                        && let Some(text) = share_of_index(s, s.text_files, Some(s.text_chunks))
                    {
                        widgets::small(ui, text);
                    }
                });
            Row::new("Documents")
                .help("PDF, Office, EPUB, subtitles, and CSV.")
                .show(ui, |ui, _| {
                    let mut on = self.config.formats.documents_enabled();
                    if widgets::switch(ui, &mut on, "Index documents").changed() {
                        self.config.formats.documents.enabled = on.then_some(true);
                        changed = true;
                    }
                    if let Some(s) = s
                        && let Some(text) =
                            share_of_index(s, s.document_files, Some(s.document_chunks))
                    {
                        widgets::small(ui, text);
                    }
                });
            Row::new("Code")
                .help("Searched with “code:” queries. Skips secrets and gitignored files.")
                .show(ui, |ui, _| {
                    let mut on = self.config.formats.code_enabled();
                    if widgets::switch(ui, &mut on, "Index code").changed() {
                        self.config.formats.code.enabled = on.then_some(true);
                        changed = true;
                    }
                    if let Some(s) = s
                        && let Some(text) = share_of_index(s, s.code_files, Some(s.code_chunks))
                    {
                        widgets::small(ui, text);
                    }
                });
            let sessions_on = self.config.formats.sessions_enabled();
            let (sessions_help, tone) = if sessions_on && !self.config.encryption.on() {
                (
                    "Enable index encryption in Security to protect transcripts.",
                    Tone::Warn,
                )
            } else {
                ("Transcripts and summaries.", Tone::Neutral)
            };
            Row::new("vinoWhisper sessions")
                .help(sessions_help)
                .tone(tone)
                .show(ui, |ui, _| {
                    let mut on = sessions_on;
                    if widgets::switch(ui, &mut on, "Index vinoWhisper sessions").changed() {
                        self.config.formats.sessions.enabled = on.then_some(true);
                        changed = true;
                    }
                    if let Some(s) = s
                        && let Some(text) =
                            share_of_index(s, s.session_files, Some(s.session_chunks))
                    {
                        widgets::small(ui, text);
                    }
                });
            if let Some(s) = s
                && s.sessions_unread > 0
            {
                let n = s.sessions_unread;
                Row::new("Unreadable")
                    .help(&format!(
                        "{n} {} unreadable (newer format or damaged).",
                        if n == 1 { "session" } else { "sessions" }
                    ))
                    .tone(Tone::Error)
                    .show(ui, |_, _| {});
            }
        });
        changed
    }

    fn images(&mut self, ui: &mut egui::Ui, s: Option<&Status>) -> bool {
        let p = theme::palette(ui.ctx());
        let mut changed = false;
        widgets::group_label(ui, "Images");
        widgets::group(ui, |ui| {
            let mut images = self.config.formats.images_enabled();
            let images_help = if s.is_some_and(|s| s.images_model_present) {
                "Search photos by content and text."
            } else {
                "Search photos by content and text (downloads vision model)."
            };
            Row::new("Index images")
                .help(images_help)
                .show(ui, |ui, _| {
                    if widgets::switch(ui, &mut images, "Index images").changed() {
                        self.config.formats.images.enabled = images.then_some(true);
                        changed = true;
                    }
                    if let Some(s) = s
                        && let Some(text) = share_of_index(s, s.image_files, None)
                    {
                        widgets::small(ui, text);
                    }
                });
            if images
                && let Some(s) = s
                && !s.images_model_present
            {
                Row::new("").tint(p.warn_tint).custom(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            icons::icon(ui, Icon::Warning, 16.0, p.warn);
                            let shown = ui
                                .add(egui::Label::new("Vision model isn't downloaded yet.").wrap());
                            a11y::live(&shown);
                        });
                        None
                    },
                    |ui, _| {
                        if s.fetching {
                            fetch_progress(ui, s);
                        } else if ui.add(Button::primary("Download").small()).clicked() {
                            self.link.send(Request::FetchModel);
                        }
                    },
                );
            }
            if images {
                let custom_extensions = self.config.formats.images.extensions.is_some();
                Row::new("Image types").show(ui, |ui, named| {
                    if custom_extensions
                        && a11y::for_what(ui.add(Button::ghost("Default").small()), "Image types")
                            .clicked()
                    {
                        self.config.formats.images.extensions = None;
                        self.image_extensions = None;
                        changed = true;
                    }
                    let current = self
                        .config
                        .formats
                        .images
                        .extensions
                        .clone()
                        .unwrap_or_else(|| {
                            DEFAULT_IMAGE_EXTENSIONS
                                .iter()
                                .map(|&e| e.to_owned())
                                .collect()
                        })
                        .join(", ");
                    let text = self.image_extensions.get_or_insert(current);
                    let width = ui.available_width().min(220.0);
                    let response = named(ui.add(widgets::field(text, "", width)));
                    if response.lost_focus() {
                        let typed: Vec<String> = text
                            .split([',', ' '])
                            .map(|e| e.trim().trim_start_matches('.').to_ascii_lowercase())
                            .filter(|e| !e.is_empty())
                            .collect();
                        let mut next = self.config.formats.clone();
                        next.images.extensions = (!typed.is_empty()
                            && typed != DEFAULT_IMAGE_EXTENSIONS)
                            .then_some(typed);
                        match next.image_extensions() {
                            Ok(_) => {
                                if next != self.config.formats {
                                    self.config.formats = next;
                                    changed = true;
                                }
                                self.image_extensions = None;
                            }
                            Err(e) => self.notice = Some(format!("{e:#}")),
                        }
                    }
                });
            }
        });
        changed
    }

    fn media(&mut self, ui: &mut egui::Ui, s: Option<&Status>) -> bool {
        let p = theme::palette(ui.ctx());
        let mut changed = false;
        widgets::group_label(ui, "Media");
        widgets::group(ui, |ui| {
            let media = self.config.formats.media_enabled();
            let media_help = if s.is_some_and(|s| s.media_model_present) {
                "Audio and video, indexed on AC power."
            } else if s.is_some_and(|s| s.images_model_present) {
                "Audio and video, indexed on AC power (downloads audio model)."
            } else {
                "Audio and video, indexed on AC power (downloads audio and vision models)."
            };
            Row::new("Index media").help(media_help).show(ui, |ui, _| {
                let mut on = media;
                if widgets::switch(ui, &mut on, "Index media").changed() {
                    self.config.formats.media.enabled = on.then_some(true);
                    changed = true;
                }
                if let Some(s) = s
                    && let Some(text) = share_of_index(s, s.media_files, Some(s.media_chunks))
                {
                    widgets::small(ui, text);
                }
            });
            if media
                && let Some(s) = s
                && !s.ffmpeg
            {
                Row::new("Unavailable")
                    .help("Requires ffmpeg (not installed).")
                    .tone(Tone::Error)
                    .show(ui, |_, _| {});
            } else if media
                && let Some(s) = s
                && !s.media_model_present
            {
                let missing = if s.images_model_present {
                    "Audio model isn't downloaded yet."
                } else {
                    "Audio and vision models aren't downloaded yet."
                };
                Row::new("").tint(p.warn_tint).custom(
                    ui,
                    |ui| {
                        ui.horizontal(|ui| {
                            icons::icon(ui, Icon::Warning, 16.0, p.warn);
                            let shown = ui.add(egui::Label::new(missing).wrap());
                            a11y::live(&shown);
                        });
                        None
                    },
                    |ui, _| {
                        if s.fetching {
                            fetch_progress(ui, s);
                        } else if ui.add(Button::primary("Download").small()).clicked() {
                            self.link.send(Request::FetchModel);
                        }
                    },
                );
            } else if media
                && let Some(s) = s
                && s.media_waiting_for_ac > 0
            {
                let n = s.media_waiting_for_ac;
                Row::new("Waiting")
                    .help(&format!(
                        "{} {} waiting for AC power.",
                        count(n as i64),
                        if n == 1 { "file is" } else { "files are" }
                    ))
                    .show(ui, |_, _| {});
            }
            if media {
                let mut limit_on = self.config.formats.media_max_minutes().is_some();
                Row::new("Skip long media").show(ui, |ui, _| {
                    if widgets::switch(ui, &mut limit_on, "Skip long media").changed() {
                        self.config.formats.media.max_minutes =
                            limit_on.then_some(DEFAULT_MEDIA_MAX_MINUTES);
                        self.config.formats.media.max_hours = None;
                        changed = true;
                    }
                });
                if let Some(mut minutes) = self.config.formats.media_max_minutes() {
                    Row::new("Maximum duration").show(ui, |ui, named| {
                        widgets::small(ui, "min");
                        let response = ui
                            .add(
                                egui::DragValue::new(&mut minutes)
                                    .range(1.0..=1440.0)
                                    .speed(1.0)
                                    .custom_formatter(|m, _| {
                                        if m.fract() == 0.0 {
                                            format!("{m:.0}")
                                        } else {
                                            format!("{m:.1}")
                                        }
                                    }),
                            )
                            // DragValue's resize-arrow cursor reads as a splitter here.
                            .on_hover_cursor(egui::CursorIcon::Text);
                        let response = named(response);
                        if response.changed() {
                            self.config.formats.media.max_minutes = Some(minutes);
                            self.config.formats.media.max_hours = None;
                            self.idle_dirty = true;
                        }
                    });
                }
            }
        });
        changed
    }
}

/// What a format holds now and its share of the index, so its switch says what
/// it costs. Images count files, as each is one chunk.
fn share_of_index(s: &Status, files: i64, chunks: Option<i64>) -> Option<String> {
    if files <= 0 {
        return None;
    }
    let what = match chunks {
        Some(_) => format!("{} files", count(files)),
        None => format!("{} photos", count(files)),
    };
    let pct = chunks.unwrap_or(files) as f64 * 100.0 / s.chunks.max(1) as f64;
    Some(format!("{what} · {pct:.0}%"))
}

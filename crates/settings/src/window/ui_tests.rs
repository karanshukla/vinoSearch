//! The window as a screen reader sees it: every page rendered headless through egui_kittest,
//! which reads egui's AccessKit tree, then found and driven by role and name.

use std::sync::mpsc::Receiver;

use vino_ui::eframe::egui::accesskit::Role;
use vino_ui::eframe::egui::{Key, Theme, accesskit};
use vino_ui::egui_kittest::kittest::{NodeT, Queryable};
use vino_ui::egui_kittest::{Harness, Node};

use super::*;
use crate::control::{Partial, Request};

/// Nothing in these tests may reach the bus, run `vinosearch`, open a portal or touch the
/// user's own models: the link is detached, the doctor already answered, the models are in
/// a temp dir and no test presses Add folder…, Turn on/off or Check again.
fn window(page: Page, name: &str) -> (SettingsWindow, Receiver<Request>) {
    let dir =
        std::env::temp_dir().join(format!("vinosearch-settings-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (link, requests) = Link::detached();
    link.shared.lock().unwrap().status = Some(Ok(Status {
        model_loaded: true,
        model_present: true,
        images_model_present: true,
        media_model_present: true,
        indexing: true,
        indexed_files: 12,
        device: "CPU".into(),
        files: 40,
        chunks: 400,
        text_files: 30,
        text_chunks: 300,
        roots: vec!["/srv/notes".into()],
        model_bytes: 300_000_000,
        cache_bytes: 1_000_000,
        ..Status::default()
    }));
    link.shared.lock().unwrap().largest = Some(vec![("/srv/notes/build".into(), 200)]);
    let mut w = SettingsWindow::with(Some(page), link, dir.join("config.toml"));
    w.estimator = estimated;
    w.models_dir = Some(dir.join("models"));
    w.editors = Some(vec![App {
        id: "org.kde.kate.desktop".into(),
        name: "Kate".into(),
    }]);
    w.players = Some(vec![App {
        id: "mpv.desktop".into(),
        name: "mpv Media Player".into(),
    }]);
    w.integration = Arc::new(Mutex::new(integration::State::default()));
    w.doctor = Arc::new(Mutex::new(doctor::State {
        running: false,
        report: Some(doctor::Report {
            ok: false,
            lines: vec![
                ("NPU:".into(), "none".into()),
                ("Probe:".into(), "failed on NPU: no such device".into()),
            ],
            error: None,
        }),
    }));
    (w, requests)
}

/// What `vinosearch estimate` would say about any folder, without running it.
fn estimated(path: &Path) -> Result<estimate::Answer, String> {
    Ok(estimate::Answer {
        summary: "~1,000 files, ~10 min, ~40 MB".into(),
        note: Some("Times are at NPU rates; on the CPU indexing takes about 5x longer.".into()),
        folders: vec![estimate::Folder {
            path: path.join("raw").display().to_string(),
            summary: "~8 min, 600 files".into(),
        }],
    })
}

/// Frames until the estimate, which lands from another thread, is shown.
fn until_estimated(h: &mut Harness<'_, SettingsWindow>) {
    for _ in 0..100 {
        settle(h);
        if h.query_by_label("~1,000 files, ~10 min, ~40 MB").is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the estimate never showed");
}

/// The first frame only styles the window: fonts set in a frame arrive with the next one, and
/// the window needs its bold.
fn harness(w: SettingsWindow, size: [f32; 2], theme: Theme) -> Harness<'static, SettingsWindow> {
    let mut styled = false;
    let mut h = Harness::builder()
        .with_size(size)
        .with_theme(theme)
        .build_ui_state(
            move |ui, w: &mut SettingsWindow| {
                if !styled {
                    theme::apply(ui.ctx());
                    theme::visible_scroll_handles(ui.ctx());
                    styled = true;
                    ui.ctx().request_repaint();
                    return;
                }
                w.show(ui);
            },
            w,
        );
    settle(&mut h);
    h
}

const WIDE: [f32; 2] = [820.0, 640.0];
/// Room for every row of the longest page, as a click past the bottom edge lands nowhere.
const TALL: [f32; 2] = [820.0, 1000.0];
const NARROW: [f32; 2] = [400.0, 640.0];

/// The spinner keeps asking for frames, so a fixed few rather than `run`.
fn settle(h: &mut Harness<'_, SettingsWindow>) {
    h.run_steps(3);
}

fn sent(requests: &Receiver<Request>) -> Vec<Request> {
    requests.try_iter().collect()
}

/// Roles a user operates, and anything that takes focus; each needs a name of its own.
const CONTROLS: [Role; 11] = [
    Role::ScrollBar,
    Role::Button,
    Role::CheckBox,
    Role::Switch,
    Role::RadioButton,
    Role::TextInput,
    Role::Slider,
    Role::SpinButton,
    Role::ComboBox,
    Role::Tab,
    Role::Link,
];

fn unnamed_controls(h: &Harness<'_, SettingsWindow>) -> Vec<String> {
    h.query_all_by(|node| {
        let focusable = node.data().supports_action(accesskit::Action::Focus);
        (focusable || CONTROLS.contains(&node.role())) && !node.is_hidden()
    })
    .filter(|node: &Node<'_>| {
        node.accesskit_node()
            .label()
            .is_none_or(|label| label.trim().is_empty())
    })
    .map(|node| format!("{node:?} at {:?}", node.rect()))
    .collect()
}

#[test]
fn every_control_on_every_page_has_a_name() {
    for size in [WIDE, NARROW] {
        for page in Page::ALL {
            let (w, _requests) = window(page, "names");
            let h = harness(w, size, Theme::Light);
            let unnamed = unnamed_controls(&h);
            assert!(
                unnamed.is_empty(),
                "{} at {size:?}: unnamed controls {unnamed:#?}",
                page.title()
            );
            let mut seen = std::collections::HashSet::new();
            for node in h.query_all_by(|node| CONTROLS.contains(&node.role())) {
                let node = node.accesskit_node();
                let name = (node.role(), node.label());
                assert!(seen.insert(name.clone()), "{}: two {name:?}", page.title());
            }
        }
    }
}

#[test]
fn the_pages_are_tabs_and_clicking_one_shows_it() {
    let (w, _requests) = window(Page::Index, "tabs");
    let mut h = harness(w, WIDE, Theme::Dark);
    assert_eq!(h.root().accesskit_node().label().as_deref(), Some(TITLE));
    h.get_by_role_and_label(Role::TabList, "Pages");
    for page in Page::ALL {
        h.get_by_role_and_label(Role::Tab, page.title()).click();
        settle(&mut h);
        assert!(h.state().page == page, "{} didn't open", page.title());
        let tab = h.get_by_role_and_label(Role::Tab, page.title());
        assert_eq!(tab.accesskit_node().is_selected(), Some(true));
        let title = h.get_by_role_and_label(Role::Heading, page.title());
        assert_eq!(title.accesskit_node().data().level(), Some(1));
    }
    let others = h
        .query_all_by_role(Role::Tab)
        .filter(|tab| tab.accesskit_node().is_selected() == Some(true));
    assert_eq!(others.count(), 1, "one tab is the current page");
}

#[test]
fn tab_reaches_the_page_switcher_and_enter_or_space_switches() {
    for size in [WIDE, NARROW] {
        let (w, _requests) = window(Page::Index, "keys");
        let mut h = harness(w, size, Theme::Light);
        h.key_press(Key::Tab);
        settle(&mut h);
        assert!(
            h.get_by_role_and_label(Role::Tab, "Index").is_focused(),
            "Tab goes first to the switcher at {size:?}"
        );
        h.key_press(Key::Tab);
        settle(&mut h);
        assert!(
            h.get_by_role_and_label(Role::Tab, "Folders").is_focused(),
            "then on in page order at {size:?}"
        );
        h.key_press(Key::Enter);
        settle(&mut h);
        assert!(h.state().page == Page::Folders, "Enter at {size:?}");
        h.key_press(Key::Tab);
        settle(&mut h);
        h.key_press(Key::Space);
        settle(&mut h);
        assert!(h.state().page == Page::FileTypes, "Space at {size:?}");
    }
}

#[test]
fn index_page_buttons_reach_the_runner() {
    let (w, requests) = window(Page::Index, "index");
    let mut h = harness(w, WIDE, Theme::Light);
    for section in ["Status", "Largest folders"] {
        let heading = h.get_by_role_and_label(Role::Heading, section);
        assert_eq!(heading.accesskit_node().data().level(), Some(2));
    }
    h.get_by_label("Indexing (12 files indexed)");
    for button in ["Stop", "Check now", "Exclude /srv/notes/build"] {
        h.get_by_role_and_label(Role::Button, button).click();
        settle(&mut h);
    }
    let sent = sent(&requests);
    assert!(sent.iter().any(|r| matches!(r, Request::PauseIndexing)));
    assert!(sent.iter().any(|r| matches!(r, Request::CheckNow)));
    assert_eq!(
        h.state().config.exclude.last().map(String::as_str),
        Some("/srv/notes/build")
    );
    h.get_by_role_and_label(Role::Button, "Excluded /srv/notes/build");
}

/// Each folder's buttons say which folder they are for.
fn first_remove<'h>(h: &'h Harness<'_, SettingsWindow>) -> Node<'h> {
    h.get_by_role_and_label(Role::Button, "Remove /srv/notes")
}

#[test]
fn removing_a_folder_confirms_moves_focus_and_escape_backs_out() {
    let (w, requests) = window(Page::Folders, "folders");
    let mut h = harness(w, WIDE, Theme::Light);
    first_remove(&h).click();
    settle(&mut h);
    assert!(
        h.get_by_role_and_label(Role::Button, "Cancel").is_focused(),
        "the button clicked is gone, so focus lands on Cancel, not nowhere"
    );
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(h.state().confirm.is_none());
    first_remove(&h).click();
    settle(&mut h);
    h.get_by_role_and_label(Role::Button, "Remove and clear index /srv/notes")
        .click();
    settle(&mut h);
    let sent = sent(&requests);
    assert!(
        sent.iter()
            .any(|r| matches!(r, Request::Forget(p) if p == "/srv/notes"))
    );
}

#[test]
fn typed_folders_are_named_fields_that_take_enter() {
    let (w, requests) = window(Page::Folders, "typed");
    let mut h = harness(w, WIDE, Theme::Light);
    let add = h.get_by_role_and_label(Role::TextInput, "Folder to add");
    add.focus();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "Folder to add")
        .type_text("/srv/photos");
    settle(&mut h);
    h.key_press(Key::Enter);
    until_estimated(&mut h);
    assert!(
        sent(&requests).is_empty(),
        "nothing is indexed until the estimate is confirmed"
    );
    h.get_by_role_and_label(Role::Button, "Add and index /srv/photos")
        .click();
    settle(&mut h);
    let sent = sent(&requests);
    assert!(
        sent.iter()
            .any(|r| matches!(r, Request::Reindex(p) if p == "/srv/photos")),
        "{sent:?}"
    );
    assert!(h.state().adding.is_none());
    assert!(
        h.query_by_label("/srv/photos").is_some() && h.query_by_label("Waiting to index").is_some(),
        "listed at once, though the service hasn't registered it yet"
    );
    if let Some(Ok(s)) = &mut h.state().link.shared.lock().unwrap().status {
        s.roots.push("/srv/photos".into());
    }
    settle(&mut h);
    assert!(
        h.state().joining.is_empty(),
        "once Status lists it, it's an ordinary root"
    );
    assert!(h.query_by_label("Waiting to index").is_none());
    assert!(
        h.query_by_role_and_label(Role::Button, "Remove /srv/photos")
            .is_some()
    );
}

#[test]
fn a_typed_folder_to_exclude_is_saved_on_enter() {
    let (w, _requests) = window(Page::Folders, "typed-exclude");
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::TextInput, "Folder to exclude")
        .focus();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "Folder to exclude")
        .type_text("/srv/notes/tmp");
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(
        h.state().config.exclude.last().map(String::as_str),
        Some("/srv/notes/tmp")
    );
    let saved = std::fs::read_to_string(&h.state().config_path).unwrap();
    assert!(saved.contains("/srv/notes/tmp"), "{saved}");
}

#[test]
fn a_folder_to_add_shows_its_estimate_and_its_longest_subfolders() {
    let (w, requests) = window(Page::Folders, "estimate");
    let mut h = harness(w, WIDE, Theme::Light);
    h.state_mut().add(Target::Root, Path::new("/srv/photos"));
    until_estimated(&mut h);
    assert!(h.query_by_label("Add /srv/photos?").is_some());
    assert!(h.query_by_label("~8 min, 600 files").is_some());
    assert!(h.query_by_label_contains("at NPU rates").is_some());
    let unnamed = unnamed_controls(&h);
    assert!(unnamed.is_empty(), "{unnamed:#?}");

    h.get_by_role_and_label(Role::Button, "Exclude /srv/photos/raw")
        .click();
    settle(&mut h);
    assert_eq!(
        h.state().config.exclude.last().map(String::as_str),
        Some("/srv/photos/raw"),
        "excluding a subfolder saves it, and estimates again"
    );
    until_estimated(&mut h);
    assert!(
        h.get_by_role_and_label(Role::Button, "Excluded /srv/photos/raw")
            .accesskit_node()
            .is_disabled()
    );

    h.get_by_role_and_label(Role::Button, "Cancel adding /srv/photos")
        .click();
    settle(&mut h);
    assert!(h.state().adding.is_none());
    assert!(
        !sent(&requests)
            .iter()
            .any(|r| matches!(r, Request::Reindex(_)))
    );
}

/// The File types page, with the format switch `label` turned on from off.
fn file_types_with_switched_on(name: &str, label: &str) -> Harness<'static, SettingsWindow> {
    let (w, _requests) = window(Page::FileTypes, name);
    let mut h = harness(w, TALL, Theme::Dark);
    let switch = h.get_by_role_and_label(Role::Switch, label);
    assert_eq!(
        switch.accesskit_node().toggled(),
        Some(accesskit::Toggled::False),
        "{label} starts off"
    );
    switch.click();
    settle(&mut h);
    h
}

fn saved_config(h: &Harness<'_, SettingsWindow>) -> String {
    std::fs::read_to_string(&h.state().config_path).unwrap()
}

#[test]
fn the_image_types_field_shows_once_images_are_on_named_by_its_row() {
    let h = file_types_with_switched_on("search-images", "Index images");
    assert!(h.state().config.formats.images_enabled());
    h.get_by_role_and_label(Role::TextInput, "Image types");
}

#[test]
fn code_is_opt_in_and_saved_as_it_is_turned_on() {
    let h = file_types_with_switched_on("search-code", "Index code");
    assert!(h.state().config.formats.code_enabled());
    let saved = saved_config(&h);
    assert!(saved.contains("[formats.code]\nenabled = true"), "{saved}");
}

#[test]
fn sessions_are_opt_in_with_a_nudge_towards_encryption() {
    let h = file_types_with_switched_on("search-sessions", "Index vinoWhisper sessions");
    assert!(h.state().config.formats.sessions_enabled());
    h.get_by_label("Enable index encryption in Security to protect transcripts.");
    let saved = saved_config(&h);
    assert!(
        saved.contains("[formats.sessions]\nenabled = true"),
        "{saved}"
    );
}

#[test]
fn media_is_opt_in_and_saved_as_it_is_turned_on() {
    let h = file_types_with_switched_on("search-media", "Index media");
    assert!(h.state().config.formats.media_enabled());
    let saved = saved_config(&h);
    assert!(saved.contains("[formats.media]\nenabled = true"), "{saved}");
}

#[test]
fn media_duration_limit_defaults_to_off_and_saves_minutes_when_enabled() {
    let mut h = file_types_with_switched_on("search-media-limit", "Index media");
    assert_eq!(h.state().config.formats.media_max_minutes(), None);
    assert!(
        h.query_by_role_and_label(Role::SpinButton, "Maximum duration")
            .is_none(),
        "duration field stays hidden while the limit is off"
    );

    h.get_by_role_and_label(Role::Switch, "Skip long media")
        .click();
    settle(&mut h);
    assert_eq!(
        h.state().config.formats.media_max_minutes(),
        Some(DEFAULT_MEDIA_MAX_MINUTES)
    );
    h.get_by_role_and_label(Role::SpinButton, "Maximum duration");
    let saved = saved_config(&h);
    assert!(saved.contains("max_minutes = 60"), "{saved}");

    h.get_by_role_and_label(Role::Switch, "Skip long media")
        .click();
    settle(&mut h);
    assert_eq!(h.state().config.formats.media_max_minutes(), None);
    assert!(
        h.query_by_role_and_label(Role::SpinButton, "Maximum duration")
            .is_none()
    );
    let saved = saved_config(&h);
    assert!(!saved.contains("max_minutes"), "{saved}");
}

#[test]
fn search_page_controls_are_named_by_their_row_labels() {
    let (w, _requests) = window(Page::Search, "search");
    let h = harness(w, WIDE, Theme::Dark);
    for row in ["Text", "Images", "Code", "Media"] {
        h.get_by_role_and_label(Role::Slider, row);
        h.get_by_role_and_label(Role::SpinButton, row);
    }
}

#[test]
fn an_editor_is_picked_from_the_installed_apps() {
    let (w, _requests) = window(Page::Search, "editor-app");
    let mut h = harness(w, WIDE, Theme::Light);
    let editor = h.get_by_role_and_label(Role::ComboBox, "Editor");
    assert_eq!(
        editor.accesskit_node().value().as_deref(),
        Some("Default app")
    );
    editor.click();
    settle(&mut h);
    h.get_by_label("Kate").click();
    settle(&mut h);
    assert_eq!(
        h.state().config.editor.as_deref(),
        Some("org.kde.kate.desktop")
    );
    let saved = std::fs::read_to_string(&h.state().config_path).unwrap();
    assert!(
        saved.contains("editor = \"org.kde.kate.desktop\""),
        "{saved}"
    );
    assert!(
        h.query_by_role_and_label(Role::TextInput, "Editor command")
            .is_none()
    );
}

#[test]
fn a_player_is_picked_or_typed_as_the_editor_is() {
    let (w, _requests) = window(Page::Search, "player");
    let mut h = harness(w, WIDE, Theme::Light);
    let player = h.get_by_role_and_label(Role::ComboBox, "Player");
    assert_eq!(
        player.accesskit_node().value().as_deref(),
        Some("Default app")
    );
    player.click();
    settle(&mut h);
    h.get_by_label("mpv Media Player").click();
    settle(&mut h);
    assert_eq!(h.state().config.player.as_deref(), Some("mpv.desktop"));
    assert_eq!(h.state().config.editor, None);
    let saved = std::fs::read_to_string(&h.state().config_path).unwrap();
    assert!(saved.contains("player = \"mpv.desktop\""), "{saved}");

    h.get_by_role_and_label(Role::ComboBox, "Player").click();
    settle(&mut h);
    h.get_by_label("Custom command…").click();
    settle(&mut h);
    assert_eq!(
        h.state().config.player,
        None,
        "the app is dropped; nothing is saved until a command is typed"
    );
    assert!(
        h.query_by_role_and_label(Role::TextInput, "Editor command")
            .is_none()
    );
    h.get_by_role_and_label(Role::TextInput, "Player command")
        .focus();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "Player command")
        .type_text("mpv --start={seconds} {file}");
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(
        h.state().config.player.as_deref(),
        Some("mpv --start={seconds} {file}")
    );
}

#[test]
fn a_custom_editor_command_is_saved_when_the_field_is_left() {
    let (w, _requests) = window(Page::Search, "editor");
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::ComboBox, "Editor").click();
    settle(&mut h);
    h.get_by_label("Custom command…").click();
    settle(&mut h);
    assert_eq!(h.state().config.editor, None);
    h.get_by_role_and_label(Role::TextInput, "Editor command")
        .focus();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "Editor command")
        .type_text("foot -e nvim +{line} {file}");
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(
        h.state().config.editor.as_deref(),
        Some("foot -e nvim +{line} {file}")
    );
    let value = h
        .get_by_role_and_label(Role::ComboBox, "Editor")
        .accesskit_node()
        .value();
    assert_eq!(value.as_deref(), Some("Custom command…"));
}

#[test]
fn a_score_slider_moves_from_the_keyboard() {
    let (w, _requests) = window(Page::Search, "slider");
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::Slider, "Text").focus();
    settle(&mut h);
    h.key_press(Key::ArrowRight);
    settle(&mut h);
    let moved = h.state().config.formats.text.min_score;
    assert!(
        moved.is_some_and(|v| v > DEFAULT_TEXT_MIN_SCORE + 0.001),
        "right is closer, so the score to clear goes up: {moved:?}"
    );
    for role in [Role::Slider, Role::SpinButton] {
        let text = h.get_by_role_and_label(role, "Text").rect();
        let images = h.get_by_role_and_label(role, "Images").rect();
        let lined_up =
            (text.min.x - images.min.x).abs() < 0.5 && (text.max.x - images.max.x).abs() < 0.5;
        assert!(
            lined_up,
            "Text has its Default button and Images hasn't, yet they line up: {text:?} {images:?}"
        );
    }
    let resets: Vec<_> = h
        .get_all_by_role(Role::Button)
        .filter_map(|n| n.accesskit_node().label())
        .filter(|l| l.starts_with("Default"))
        .collect();
    assert_eq!(
        resets.len(),
        1,
        "a hidden Default button isn't there for a screen reader: {resets:?}"
    );
}

#[test]
fn model_page_controls_are_named_and_delete_asks_first() {
    let (w, requests) = window(Page::Model, "model");
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::RadioGroup, "Device");
    h.get_by_role_and_label(Role::SpinButton, "Unload after");
    h.get_by_role_and_label(Role::Slider, "Indexing share");
    h.get_by_role_and_label(Role::SpinButton, "Indexing share");
    h.get_by_role_and_label(Role::Button, "Verify");
    h.get_by_role_and_label(Role::Button, "Unload now").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::Button, "Delete…").click();
    settle(&mut h);
    assert!(h.get_by_role_and_label(Role::Button, "Cancel").is_focused());
    h.get_by_role_and_label(Role::Button, "Delete the model")
        .click();
    settle(&mut h);
    let sent = sent(&requests);
    assert!(sent.iter().any(|r| matches!(r, Request::Unload)));
    assert!(sent.iter().any(|r| matches!(r, Request::DeleteModel)));
}

#[test]
fn a_partial_download_can_be_deleted() {
    let (w, requests) = window(Page::Model, "partial");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.model_present = false;
        s.images_model_present = false;
        s.model_loaded = false;
        s.model_bytes = 306_000_000;
    }
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Incomplete, 306 MB");
    h.get_by_role_and_label(Role::Button, "Delete…").click();
    settle(&mut h);
    h.get_by_label_contains("Deletes 306 MB. Re-download to resume search and indexing.");
    h.get_by_role_and_label(Role::Button, "Delete the model")
        .click();
    settle(&mut h);
    assert!(
        sent(&requests)
            .iter()
            .any(|r| matches!(r, Request::DeleteModel))
    );
}

#[test]
fn nothing_downloaded_has_nothing_to_delete() {
    let (w, _requests) = window(Page::Model, "none");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.model_present = false;
        s.model_loaded = false;
        s.model_bytes = 0;
    }
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Not downloaded");
    assert!(
        h.get_by_role_and_label(Role::Button, "Delete…")
            .accesskit_node()
            .is_disabled()
    );
}

#[test]
fn without_the_service_the_models_are_deleted_from_disk() {
    let (w, requests) = window(Page::Model, "offline");
    w.link.shared.lock().unwrap().status = Some(Err(NOT_INSTALLED.into()));
    let models = w.models_dir.clone().unwrap();
    for name in models::ALL {
        std::fs::create_dir_all(models.join(name)).unwrap();
        std::fs::write(models.join(name).join("m.onnx"), vec![0u8; 250_000]).unwrap();
    }
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label("On disk, 1.0 MB");
    h.get_by_role_and_label(Role::Button, "Delete…").click();
    settle(&mut h);
    assert!(h.get_by_role_and_label(Role::Button, "Cancel").is_focused());
    h.get_by_role_and_label(Role::Button, "Delete the model")
        .click();
    settle(&mut h);
    assert!(!models.exists());
    h.get_by_label("Not downloaded");
    assert!(sent(&requests).is_empty());
}

#[test]
fn a_service_that_answers_with_an_error_keeps_its_models() {
    let (w, _requests) = window(Page::Model, "erroring");
    w.link.shared.lock().unwrap().status = Some(Err("the index is locked".into()));
    let models = w.models_dir.clone().unwrap();
    std::fs::create_dir_all(models.join(models::ALL[0])).unwrap();
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("the index is locked");
    assert!(h.query_by_role_and_label(Role::Button, "Delete…").is_none());
    assert!(
        models.exists(),
        "it may have them loaded, or be downloading: only it may delete them"
    );
}

#[test]
fn the_device_control_picks_by_click_and_by_arrow_keys() {
    let (w, _requests) = window(Page::Model, "device");
    let mut h = harness(w, WIDE, Theme::Light);
    let auto = h.get_by_role_and_label(Role::RadioButton, "Auto");
    assert_eq!(
        auto.accesskit_node().toggled(),
        Some(accesskit::Toggled::True)
    );
    h.get_by_role_and_label(Role::RadioButton, "CPU").click();
    settle(&mut h);
    assert_eq!(h.state().config.device.as_deref(), Some("CPU"));
    h.get_by_role_and_label(Role::RadioButton, "CPU").focus();
    settle(&mut h);
    h.key_press(Key::ArrowLeft);
    settle(&mut h);
    assert_eq!(h.state().config.device.as_deref(), Some("GPU"));
    h.key_press(Key::ArrowLeft);
    settle(&mut h);
    assert_eq!(h.state().config.device.as_deref(), Some("NPU"));
    h.key_press(Key::ArrowLeft);
    settle(&mut h);
    assert_eq!(h.state().config.device, None);
}

#[test]
fn a_failed_probe_says_so_in_words() {
    let (w, _requests) = window(Page::Hardware, "doctor");
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("This machine");
    h.get_by_label("failed on NPU: no such device");
    h.get_by_role_and_label(Role::Button, "Check again");
}

#[test]
fn index_on_battery_is_a_checkbox_saved_only_when_off() {
    let (w, _requests) = window(Page::Hardware, "battery");
    let path = w.config_path.clone();
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::Heading, "Power");
    let battery = h.get_by_role_and_label(Role::Switch, "Index on battery");
    assert_eq!(
        battery.accesskit_node().toggled(),
        Some(accesskit::Toggled::True)
    );
    battery.click();
    settle(&mut h);
    assert!(!h.state().config.index_on_battery());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("index_on_battery = false"), "{text}");
    h.get_by_role_and_label(Role::Switch, "Index on battery")
        .click();
    settle(&mut h);
    assert_eq!(h.state().config.index_on_battery, None);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("index_on_battery"), "{text}");
}

#[test]
fn the_index_page_says_why_power_holds_indexing() {
    for (key, says) in [
        (hold::CHARGER, "Waiting for AC power"),
        (hold::POWER_SAVER, "Paused (power saver)"),
    ] {
        let (w, _requests) = window(Page::Index, key);
        if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
            s.indexing = false;
            s.power_hold = key.into();
        }
        let h = harness(w, WIDE, Theme::Light);
        h.get_by_label(says);
        assert!(h.query_by_role_and_label(Role::Button, "Stop").is_none());
    }
}

#[test]
fn the_index_page_lists_documents_indexed_in_part() {
    let (w, _requests) = window(Page::Index, "partial");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.indexing_rest = true;
        s.partial = (0..5)
            .map(|i| Partial {
                path: format!("/srv/books/book{i}.pdf"),
                unit: "page".into(),
                done: 120,
                total: 1640,
            })
            .collect();
        s.partial[1].unit = "chapter".into();
        s.partial[1].done = 30;
        s.partial[1].total = 41;
    }
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Finishing long documents…");
    h.get_by_label("book0.pdf");
    h.get_by_label("book1.pdf");
    h.get_by_label(", 30 of 41 chapters");
    assert_eq!(h.query_all_by_label(", 120 of 1,640 pages").count(), 2);
    h.get_by_label("and 2 more");
    assert!(h.query_by_label("book3.pdf").is_none());
}

#[test]
fn integration_switches_say_their_state_in_words() {
    let (w, _requests) = window(Page::Integration, "integration");
    let h = harness(w, WIDE, Theme::Dark);
    assert_eq!(h.get_all_by_label("Off").count(), 4);
    for place in ["KRunner", "GNOME Shell", "App menu", "Search service"] {
        h.get_by_role_and_label(Role::Button, &format!("Turn on {place}"));
    }
    h.get_by_label("vinosearch doctor");
}

#[test]
fn a_notice_is_announced_when_it_appears() {
    let (mut w, _requests) = window(Page::Index, "notice");
    w.notice = Some("Couldn't save the settings".into());
    let mut h = harness(w, WIDE, Theme::Light);
    let notice = h.get_by_label("Couldn't save the settings");
    assert_eq!(notice.accesskit_node().live(), accesskit::Live::Assertive);
    h.get_by_role_and_label(Role::Button, "Dismiss").click();
    settle(&mut h);
    assert!(h.state().notice.is_none());
}

#[test]
fn a_greyed_out_button_says_it_is_disabled() {
    let (w, _requests) = window(Page::Folders, "disabled");
    let mut h = harness(w, WIDE, Theme::Light);
    let disabled = |h: &Harness<'_, SettingsWindow>, name: &str| {
        h.get_by_role_and_label(Role::Button, name)
            .accesskit_node()
            .is_disabled()
    };
    assert!(
        disabled(&h, "Re-index /srv/notes"),
        "the window's status is mid-index"
    );
    assert!(disabled(&h, "Add to included"));
    h.get_by_role_and_label(Role::TextInput, "Folder to add")
        .click();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "Folder to add")
        .type_text("/srv/more");
    settle(&mut h);
    assert!(!disabled(&h, "Add to included"));
}

/// With nothing changing the frames stop: `run` panics if the spinner keeps asking.
#[test]
fn reduced_motion_stops_the_spinner() {
    let (w, _requests) = window(Page::Index, "still");
    let mut h = harness(w, WIDE, Theme::Light);
    h.ctx.all_styles_mut(|style| style.animation_time = 0.0);
    h.run_steps(2);
    h.run();
}

#[test]
fn large_text_clips_nothing_at_either_width() {
    for size in [WIDE, NARROW] {
        for page in Page::ALL {
            let (w, _requests) = window(page, "large");
            let mut h = harness(w, size, Theme::Light);
            h.ctx.set_zoom_factor(1.5);
            settle(&mut h);
            let right = h.ctx.content_rect().right();
            let clipped: Vec<_> = h
                .query_all_by(|node| CONTROLS.contains(&node.role()) && !node.is_hidden())
                .filter(|node| node.rect().max.x > right + 0.5)
                .map(|node| format!("{node:?} at {:?}", node.rect()))
                .collect();
            assert!(
                clipped.is_empty(),
                "{} at {size:?}: past the right edge {clipped:#?}",
                page.title()
            );
        }
    }
}

#[test]
fn a_full_screen_window_puts_a_page_s_groups_in_two_columns() {
    for (page, left, right) in [
        (Page::Index, "Status", "Largest folders"),
        (Page::Folders, "Included", "Excluded"),
        (Page::FileTypes, "Text and documents", "Images"),
        (Page::Search, "Opening results", "Match threshold"),
        (Page::Model, "EmbeddingGemma 2", "Running"),
        (Page::Hardware, "This machine", "Power"),
        (Page::Integration, "Search places", "Service"),
    ] {
        let (w, _requests) = window(page, "columns");
        let h = harness(w, [1440.0, 900.0], Theme::Light);
        let group = |label: &str| {
            let mut found = h
                .query_all_by_role_and_label(Role::Heading, label)
                .filter(|n| n.accesskit_node().data().level() == Some(2));
            found
                .next()
                .unwrap_or_else(|| panic!("no group {label}"))
                .rect()
        };
        let (left, right) = (group(left), group(right));
        assert_eq!(left.top(), right.top(), "{}", page.title());
        assert!(right.left() > left.right(), "{}", page.title());
    }
}

/// Twice the size is past the sidebar's breakpoint, so the tabs take over.
#[test]
fn zoom_keeps_every_page_usable() {
    for page in Page::ALL {
        let (w, _requests) = window(page, "zoom");
        let mut h = harness(w, WIDE, Theme::Light);
        h.ctx.set_zoom_factor(2.0);
        settle(&mut h);
        h.get_by_role_and_label(Role::Tab, page.title());
        assert!(unnamed_controls(&h).is_empty(), "{}", page.title());
    }
}

/// The Security page over a runner that says whether there's a TPM, and how the index is
/// encrypted.
fn security(name: &str, edit: impl FnOnce(&mut Status)) -> (SettingsWindow, Receiver<Request>) {
    let (w, requests) = window(Page::Security, name);
    if let Some(Ok(s)) = w.link.shared.lock().unwrap().status.as_mut() {
        edit(s);
    }
    (w, requests)
}

#[test]
fn encryption_is_saved_and_applied_at_once() {
    let (w, requests) = security("encrypt", |s| s.tpm = true);
    let path = w.config_path.clone();
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Not encrypted");
    assert!(
        h.query_by_label("Host-key fallback").is_none(),
        "with a TPM there's nothing to say about doing without one"
    );
    h.get_by_role_and_label(Role::Switch, "Encrypt the index")
        .click();
    settle(&mut h);
    assert!(h.state().config.encryption.on());
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("[encryption]\nenabled = true"), "{text}");
    assert!(
        sent(&requests)
            .iter()
            .any(|r| matches!(r, Request::ApplyEncryption))
    );
    h.get_by_label("Encrypting…");
}

#[test]
fn no_tpm_refuses_encryption_until_the_host_key_is_allowed() {
    let (w, requests) = security("notpm", |_| {});
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label("No usable TPM found. Enable host-key fallback below first.");
    assert!(
        h.get_by_role_and_label(Role::Switch, "Encrypt the index")
            .accesskit_node()
            .is_disabled()
    );
    assert!(sent(&requests).is_empty());
    h.get_by_role_and_label(Role::Switch, "Host-key fallback")
        .click();
    settle(&mut h);
    assert!(
        !h.get_by_role_and_label(Role::Switch, "Encrypt the index")
            .accesskit_node()
            .is_disabled()
    );
    h.get_by_role_and_label(Role::Switch, "Encrypt the index")
        .click();
    settle(&mut h);
    let c = &h.state().config.encryption;
    assert!(c.on() && c.host_key_allowed());
}

#[test]
fn without_systemd_creds_the_keyring_is_used_and_waited_for() {
    let (w, requests) = security("keyring", |s| s.new_seal = "keyring".into());
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label_contains("Stores the key in your desktop keyring.");
    assert!(
        h.query_by_label("Host-key fallback").is_none(),
        "no TPM, but nothing to allow: the keyring is what there is"
    );
    h.get_by_role_and_label(Role::Switch, "Encrypt the index")
        .click();
    settle(&mut h);
    assert!(h.state().config.encryption.on());
    assert!(
        sent(&requests)
            .iter()
            .any(|r| matches!(r, Request::ApplyEncryption))
    );
}

#[test]
fn a_keyring_index_waiting_for_its_key_offers_to_unlock_it() {
    let (w, requests) = security("keyring-waiting", |s| {
        s.new_seal = "keyring".into();
        s.encrypted = true;
        s.seal = "keyring".into();
        s.seal_waiting = "the keyring is locked".into();
    });
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Encrypted (waiting for key)");
    h.get_by_label_contains("Key unavailable (the keyring is locked)");
    h.get_by_role_and_label(Role::Button, "Unlock…").click();
    settle(&mut h);
    assert!(
        sent(&requests)
            .iter()
            .any(|r| matches!(r, Request::ApplyEncryption))
    );
}

#[test]
fn an_encrypted_index_says_what_seals_it_and_a_new_key_asks_first() {
    let (w, requests) = security("rekey", |s| {
        s.tpm = true;
        s.encrypted = true;
        s.seal = "tpm".into();
        s.seal_broken = "Failed to unseal secret using TPM2".into();
    });
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Encrypted (TPM)");
    h.get_by_label_contains("Rebuilding the index.");
    h.get_by_role_and_label(Role::Button, "New key…").click();
    settle(&mut h);
    assert!(h.get_by_role_and_label(Role::Button, "Cancel").is_focused());
    h.get_by_role_and_label(Role::Button, "Replace the key")
        .click();
    settle(&mut h);
    assert!(sent(&requests).iter().any(|r| matches!(r, Request::Rekey)));
}

const LEGEND: [&str; 4] = ["Text 50%", "Code 25%", "Sessions <1%", "Media 25%"];

/// The Index page narrow enough that the share bar's legend runs onto a second row.
fn index_bar(name: &str) -> Harness<'static, SettingsWindow> {
    let (w, _requests) = window(Page::Index, name);
    if let Some(Ok(s)) = w.link.shared.lock().unwrap().status.as_mut() {
        s.chunks = 400;
        s.text_chunks = 200;
        s.code_chunks = 100;
        s.session_chunks = 1;
        s.media_chunks = 99;
    }
    let mut h = harness(w, [420.0, 900.0], Theme::Light);
    settle(&mut h);
    h
}

#[test]
fn the_index_bar_shows_every_kind_indexed() {
    let h = index_bar("bar");
    for legend in LEGEND {
        h.get_by_label(legend);
    }
}

/// A label squeezed into the row's end would wrap a character a line, and
/// stand far taller than it is wide.
#[test]
fn each_legend_entry_stays_on_one_line() {
    let h = index_bar("legend");
    for legend in LEGEND {
        let rect = h.get_by_label(legend).rect();
        assert!(rect.height() < 24.0, "{legend} is {rect:?}");
    }
}

#[test]
fn the_media_row_says_how_many_files_wait_for_a_charger() {
    for (waiting, says) in [
        (12, Some("12 files are waiting for AC power.")),
        (1, Some("1 file is waiting for AC power.")),
        (0, None),
    ] {
        let (mut w, _requests) = window(Page::FileTypes, &format!("media-ac-{waiting}"));
        w.config.formats.media.enabled = Some(true);
        if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
            s.ffmpeg = true;
            s.media_waiting_for_ac = waiting;
        }
        let h = harness(w, WIDE, Theme::Light);
        match says {
            Some(text) => {
                h.get_by_label(text);
            }
            None => assert!(h.query_by_label_contains("waiting for AC power").is_none()),
        }
    }
}

#[test]
fn a_reindex_says_when_it_found_nothing() {
    let (w, requests) = window(Page::Folders, "reindex");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.indexing = false;
        s.walks = Some(Vec::new());
    }
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::Button, "Re-index /srv/notes")
        .click();
    settle(&mut h);
    assert!(
        sent(&requests)
            .iter()
            .any(|r| matches!(r, Request::Reindex(p) if p == "/srv/notes"))
    );
    assert!(h.query_by_label("Checking…").is_some());
    assert!(h.query_by_label("Up to date").is_none());

    if let Some(Ok(s)) = &mut h.state().link.shared.lock().unwrap().status {
        s.walks = Some(vec![crate::control::Walk {
            root: "/srv/notes".into(),
            found: 0,
            seq: 1,
            error: String::new(),
        }]);
    }
    settle(&mut h);
    assert!(h.query_by_label("Checking…").is_none());
    assert!(h.query_by_label("Up to date").is_some());
}

#[test]
fn paused_indexing_shows_paused_chip() {
    let (w, _requests) = window(Page::Index, "paused");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.paused = true;
    }
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Paused");
    h.get_by_label("Paused. Already-indexed files remain searchable.");
    assert!(h.query_by_label("Stopped").is_none());
}

#[test]
fn temporary_key_puts_short_chip_and_detail_in_help() {
    let (w, _requests) = security("temp-key", |s| {
        s.encrypted = true;
        s.seal = String::new();
    });
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Encrypted (temporary key)");
    h.get_by_label("Key couldn't be sealed; index will rebuild on next start.");
}

#[test]
fn download_sizes_hide_when_models_are_present() {
    let (w, _requests) = window(Page::FileTypes, "dl-present");
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Search photos by content and text.");
    h.get_by_label("Audio and video, indexed on AC power.");

    let (w, _requests) = window(Page::FileTypes, "dl-audio-only");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.media_model_present = false;
    }
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Audio and video, indexed on AC power (downloads audio model).");

    let (w, _requests) = window(Page::FileTypes, "dl-neither");
    if let Some(Ok(s)) = &mut w.link.shared.lock().unwrap().status {
        s.images_model_present = false;
        s.media_model_present = false;
    }
    let h = harness(w, WIDE, Theme::Light);
    h.get_by_label("Search photos by content and text (downloads vision model).");
    h.get_by_label("Audio and video, indexed on AC power (downloads audio and vision models).");
}

#[test]
fn custom_image_types_offer_a_default_reset_button() {
    let (mut w, _requests) = window(Page::FileTypes, "image-types-default");
    w.config.formats.images.enabled = Some(true);
    w.config.formats.images.extensions = Some(vec!["jpg".into(), "png".into()]);
    let mut h = harness(w, WIDE, Theme::Light);
    h.get_by_role_and_label(Role::Button, "Default Image types")
        .click();
    settle(&mut h);
    assert_eq!(h.state().config.formats.images.extensions, None);
    assert!(
        h.query_by_role_and_label(Role::Button, "Default Image types")
            .is_none()
    );
}

#[test]
fn the_system_title_bar_is_off_until_switched_on_and_saved() {
    let (mut w, _requests) = window(Page::Integration, "title-bar");
    w.app_title_bar = true;
    let config = w.config_path.clone();
    let mut h = harness(w, TALL, Theme::Light);
    h.get_by_role_and_label(Role::Switch, "System title bar")
        .click_accesskit();
    settle(&mut h);
    assert!(!h.state().app_title_bar);
    assert!(Config::load(&config).unwrap().system_title_bar());
    h.get_by_role_and_label(Role::Switch, "System title bar")
        .click_accesskit();
    settle(&mut h);
    assert!(h.state().app_title_bar);
    assert_eq!(Config::load(&config).unwrap().system_title_bar, None);
}

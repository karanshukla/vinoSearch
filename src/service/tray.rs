//! The tray icon: in the panel while indexing runs, hidden otherwise (#235).
//!
//! The item is registered for the runner's life and is Passive between runs,
//! which panels hide (Plasma in the tray's hidden list). Unregistering would
//! hide it too, but Plasma 6.7 then shows its generic "background app" entry
//! for the windowless Flatpak: it leaves that out only while the same Flatpak
//! instance has its own item registered. vinoWhisper's tray never goes away,
//! so it never gets one.
//!
//! It turns Active once indexing has run for `SHOW_AFTER` polls and Passive
//! after `HIDE_AFTER` quiet ones, so one changed file doesn't flash it. It
//! stays Active while paused with work left, to offer Resume.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_channel::oneshot;
use ksni::menu::StandardItem;
use ksni::{Category, MenuItem, ToolTip};
use vinosearch_shared::dbus::names;
use vinosearch_shared::sandbox;

use crate::service::worker::{Job, Status};

pub mod icon;

const POLL: Duration = Duration::from_secs(1);
const SHOW_AFTER: u32 = 3;
const HIDE_AFTER: u32 = 5;

/// `vino_ui::tray::MenuIcon`'s names, by what the item does, as in every
/// vinoPilot tray (vinoUserInterface's DESIGN.md, "Tray menus"). Copied, not
/// linked: vino-ui needs a newer Rust than this crate's MSRV.
mod menu_icon {
    pub const INFO: &str = "dialog-information-symbolic";
    pub const PAUSE: &str = "window-close-symbolic";
    pub const RESUME: &str = "view-refresh-symbolic";
    pub const SETTINGS: &str = "preferences-system-symbolic";
    pub const QUIT: &str = "application-exit-symbolic";
}

pub type Quit = Arc<Mutex<Option<oneshot::Sender<()>>>>;

/// What the icon says, read from `Status` once a `POLL`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    paused: bool,
    files: u64,
    rest: bool,
}

impl View {
    fn of(status: &Status) -> View {
        View {
            paused: status.paused.load(Ordering::Relaxed),
            files: status.indexed_files.load(Ordering::Relaxed),
            rest: status.indexing_rest.load(Ordering::Relaxed),
        }
    }

    fn text(&self) -> String {
        let files = match self.files {
            0 => String::new(),
            1 => " (1 file indexed)".into(),
            n => format!(" ({n} files indexed)"),
        };
        if self.paused {
            format!("Indexing paused{files}")
        } else if self.rest {
            format!("Finishing long documents and scans{files}")
        } else {
            format!("Indexing{files}")
        }
    }
}

/// Whether the icon is up, from one reading a `POLL`.
#[derive(Default)]
struct Shown {
    up: bool,
    /// Readings in a row that disagree with `up`.
    against: u32,
}

impl Shown {
    /// True when `up` changed.
    fn next(&mut self, wanted: bool) -> bool {
        if wanted == self.up {
            self.against = 0;
            return false;
        }
        self.against += 1;
        let needed = if wanted { SHOW_AFTER } else { HIDE_AFTER };
        if self.against < needed {
            return false;
        }
        self.up = wanted;
        self.against = 0;
        true
    }
}

/// What the tray was last given. Each update wakes ksni's threads and compares the whole menu, so
/// one that changes nothing is skipped.
#[derive(Default)]
struct Given(Option<(View, bool)>);

impl Given {
    /// Whether to give the tray `view` and `active`: they're new, or a click changed the tray's
    /// own copy since (pinned by `tests::the_tray_is_updated_only_for_a_change_or_a_click`).
    fn next(&mut self, view: &View, active: bool, clicked: bool) -> bool {
        let new = Some((view.clone(), active));
        if !clicked && self.0 == new {
            return false;
        }
        self.0 = new;
        true
    }
}

fn wanted(status: &Status) -> bool {
    status.indexing() || (status.paused.load(Ordering::Relaxed) && status.work.pending())
}

struct Tray {
    status: Arc<Status>,
    jobs: std::sync::mpsc::Sender<Job>,
    quit: Quit,
    view: View,
    active: bool,
    /// Pause or Resume was clicked, which sets `view` here.
    clicked: Arc<AtomicBool>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "vinosearch".into()
    }

    fn title(&self) -> String {
        "vinoSearch".into()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn status(&self) -> ksni::Status {
        if self.active {
            ksni::Status::Active
        } else {
            ksni::Status::Passive
        }
    }

    /// `<icon>-symbolic`, installed natively and exported by the Flatpak, as
    /// the other vinoPilot trays ask for theirs; the pixmaps are the fallback.
    fn icon_name(&self) -> String {
        format!("{}-symbolic", names().icon)
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        static ICONS: std::sync::OnceLock<Vec<ksni::Icon>> = std::sync::OnceLock::new();
        ICONS.get_or_init(icon::pixmaps).clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: "vinoSearch".into(),
            description: self.view.text(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        crate::service::krunner::launch_settings(&[]);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let (label, icon) = if self.view.paused {
            ("Resume indexing", menu_icon::RESUME)
        } else {
            ("Pause indexing", menu_icon::PAUSE)
        };
        vec![
            StandardItem {
                label: self.view.text(),
                icon_name: menu_icon::INFO.into(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: label.into(),
                icon_name: icon.into(),
                activate: Box::new(|tray: &mut Self| {
                    let pause = !tray.view.paused;
                    tray.status.paused.store(pause, Ordering::Relaxed);
                    if !pause {
                        let _ = tray.jobs.send(Job::Retry);
                    }
                    tray.view = View::of(&tray.status);
                    tray.clicked.store(true, Ordering::Relaxed);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings…".into(),
                icon_name: menu_icon::SETTINGS.into(),
                activate: Box::new(|_: &mut Self| crate::service::krunner::launch_settings(&[])),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                icon_name: menu_icon::QUIT.into(),
                activate: Box::new(|tray: &mut Self| {
                    if let Some(quit) = tray.quit.lock().unwrap().take() {
                        let _ = quit.send(());
                    }
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    // No tray host (GNOME without the AppIndicator extension, a panel not up
    // yet) is no reason to stop: search works without the icon.
    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        true
    }
}

/// Register the item and keep it current for the runner's life.
pub fn spawn(status: Arc<Status>, jobs: std::sync::mpsc::Sender<Job>, quit: Quit) {
    use ksni::blocking::TrayMethods;
    let clicked = Arc::new(AtomicBool::new(false));
    let tray = Tray {
        status: status.clone(),
        jobs,
        quit,
        view: View::of(&status),
        active: false,
        clicked: clicked.clone(),
    };
    // A Flatpak may not own the item's well-known name.
    let handle = match tray
        .disable_dbus_name(sandbox::flatpak_id().is_some())
        .assume_sni_available(true)
        .spawn()
    {
        Ok(h) => h,
        Err(e) => {
            eprintln!("no tray icon: {e}");
            return;
        }
    };
    std::thread::spawn(move || {
        let mut shown = Shown::default();
        let mut given = Given::default();
        loop {
            std::thread::sleep(POLL);
            shown.next(wanted(&status));
            let clicked = clicked.swap(false, Ordering::Relaxed);
            let (view, active) = (View::of(&status), shown.up);
            if !given.next(&view, active, clicked) {
                continue;
            }
            handle.update(|tray| {
                if tray.view != view || tray.active != active {
                    tray.view = view;
                    tray.active = active;
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_run_shows_no_icon_and_a_long_one_does() {
        let mut s = Shown::default();
        assert!(!s.next(true));
        assert!(!s.next(false), "one changed file came and went");
        assert!(!s.up);
        for _ in 1..SHOW_AFTER {
            assert!(!s.next(true));
        }
        assert!(s.next(true));
        assert!(s.up);
    }

    #[test]
    fn the_icon_outlasts_a_gap_between_files() {
        let mut s = Shown {
            up: true,
            against: 0,
        };
        for _ in 1..HIDE_AFTER {
            assert!(!s.next(false));
        }
        assert!(!s.next(true), "the next file started");
        for _ in 1..HIDE_AFTER {
            assert!(!s.next(false));
        }
        assert!(s.next(false));
        assert!(!s.up);
    }

    #[test]
    fn the_tray_is_updated_only_for_a_change_or_a_click() {
        let status = Status::new("CPU");
        let mut g = Given::default();
        let v = View::of(&status);
        assert!(g.next(&v, false, false), "the first reading");
        assert!(!g.next(&v, false, false));
        assert!(g.next(&v, true, false), "the icon came up");
        assert!(!g.next(&v, true, false));
        assert!(
            g.next(&v, true, true),
            "paused by a click, resumed elsewhere before this reading"
        );
        status.paused.store(true, Ordering::Relaxed);
        assert!(g.next(&View::of(&status), true, false));
    }

    #[test]
    fn a_paused_run_with_work_left_keeps_its_icon() {
        let status = Status::new("CPU");
        assert!(!wanted(&status));
        status.paused.store(true, Ordering::Relaxed);
        assert!(!wanted(&status), "paused with nothing to do");
        status
            .work
            .changed([std::path::PathBuf::from("/home/u/a.txt")]);
        assert!(!status.indexing(), "held");
        assert!(
            wanted(&status),
            "held, with a file waiting: Resume is offered"
        );
        status.paused.store(false, Ordering::Relaxed);
        assert!(wanted(&status));
    }

    #[test]
    fn the_text_says_what_is_happening() {
        let v = |paused, files, rest| View {
            paused,
            files,
            rest,
        };
        assert_eq!(v(false, 0, false).text(), "Indexing");
        assert_eq!(v(false, 1, false).text(), "Indexing (1 file indexed)");
        assert_eq!(
            v(true, 12, false).text(),
            "Indexing paused (12 files indexed)"
        );
        assert_eq!(
            v(false, 0, true).text(),
            "Finishing long documents and scans"
        );
    }
}

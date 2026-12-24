//! Where the search window's results come from, and where its actions go: the
//! runner's `Control1` in the app, a fake in the tests. Called from a thread of
//! its own, as `control::Link` does, so a search that loads the model first
//! never stalls a frame.

use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use vino_ui::eframe::egui;
use vinosearch_shared::dbus::{self, results, status};
use zbus::{OwnedVariant, Variant};

/// What a result is, as the window groups them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Document,
    /// A photo, or text read in one.
    Image,
    /// Source code, which only a `code:` query finds, alone.
    Code,
    /// A vinoWhisper session's transcript or summary.
    Session,
    /// An audio or video file, by its sound or picture.
    Media,
}

/// One file a search found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub path: String,
    pub kind: Kind,
    pub score: f64,
    /// The matching text, flattened; empty for a photo.
    pub snippet: String,
    /// What `at` counts: "line", "page", "slide", ..., "second" for audio
    /// and video (from 0); empty for nothing.
    pub unit: String,
    /// Where the match is, from 1; 0 for nowhere in particular.
    pub at: u32,
    /// Unix seconds.
    pub mtime: i64,
}

impl Found {
    pub fn name(&self) -> &str {
        Path::new(&self.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&self.path)
    }

    pub fn folder(&self) -> &Path {
        Path::new(&self.path).parent().unwrap_or(Path::new("/"))
    }

    /// Whether the match is a time in an audio or video file, or in the
    /// recording a session was made from.
    pub fn timed(&self) -> bool {
        self.unit == "second"
    }

    /// "page 4", "line 12", "04:05" into a media file; empty when the match
    /// has no place to name.
    pub fn place(&self) -> String {
        if self.timed() {
            let (h, m, s) = (self.at / 3600, self.at / 60 % 60, self.at % 60);
            if h > 0 {
                format!("{h}:{m:02}:{s:02}")
            } else {
                format!("{m:02}:{s:02}")
            }
        } else if self.unit.is_empty() || self.at == 0 {
            String::new()
        } else {
            format!("{} {}", self.unit, self.at)
        }
    }

    /// The extension, lowercased; empty for none.
    pub fn extension(&self) -> String {
        Path::new(&self.path)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
    }
}

pub trait Source: Send + 'static {
    /// The window is open: a search is likely.
    fn prepare(&mut self);
    fn search(&mut self, query: &str) -> Result<Vec<Found>, String>;
    /// The indexed folders, for the folder filter.
    fn roots(&mut self) -> Result<Vec<String>, String>;
    /// Open `path` at `at` (0 for the top), as KRunner opens a match.
    fn open(&mut self, path: &str, at: u32) -> Result<(), String>;
    /// Play `path`, or the recording a session was made from, at `second`.
    fn play(&mut self, path: &str, second: u32) -> Result<(), String>;
    fn open_folder(&mut self, path: &str) -> Result<(), String>;
    /// Put `path` on the clipboard as a file.
    fn copy(&mut self, path: &str) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// The query, and a number the answer comes back with.
    Search(u64, String),
    Open(String, u32),
    Play(String, u32),
    OpenFolder(String),
    Copy(String),
}

#[derive(Default)]
pub struct Answers {
    /// The latest search answered, by its number.
    pub results: Option<(u64, Result<Vec<Found>, String>)>,
    pub roots: Vec<String>,
    /// Why the last action failed, until the window shows it.
    pub refused: Option<String>,
    /// Said once an action is done, until the window shows it.
    pub done: Option<String>,
}

pub struct Link {
    asks: Sender<Ask>,
    pub shared: Arc<Mutex<Answers>>,
    /// Set by the window's first frame, to wake it when an answer lands.
    ctx: Arc<OnceLock<egui::Context>>,
}

impl Link {
    pub fn start(mut source: impl Source) -> Self {
        let (asks, rx): (Sender<Ask>, Receiver<Ask>) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Answers::default()));
        let ctx: Arc<OnceLock<egui::Context>> = Arc::default();
        let (out, wake) = (Arc::clone(&shared), Arc::clone(&ctx));
        std::thread::spawn(move || {
            let repaint = || {
                if let Some(ctx) = wake.get() {
                    ctx.request_repaint();
                }
            };
            source.prepare();
            if let Ok(roots) = source.roots() {
                out.lock().unwrap_or_else(|e| e.into_inner()).roots = roots;
                repaint();
            }
            while let Ok(ask) = rx.recv() {
                let ask = newest_search(&rx, &mut source, &out, ask);
                run(&mut source, &out, ask);
                repaint();
            }
        });
        Link { asks, shared, ctx }
    }

    pub fn attach(&self, ctx: &egui::Context) {
        let _ = self.ctx.set(ctx.clone());
    }

    /// Fails only once the thread has stopped, which it does with the window.
    pub fn send(&self, ask: Ask) {
        let _ = self.asks.send(ask);
    }
}

/// Only the newest of the searches waiting is worth running; anything else
/// queued among them is run as it comes.
fn newest_search(
    rx: &Receiver<Ask>,
    source: &mut impl Source,
    out: &Mutex<Answers>,
    mut ask: Ask,
) -> Ask {
    while let Ask::Search(..) = ask {
        match rx.try_recv() {
            Ok(next @ Ask::Search(..)) => ask = next,
            Ok(other) => {
                run(source, out, ask);
                ask = other;
            }
            Err(_) => break,
        }
    }
    ask
}

fn run(source: &mut impl Source, out: &Mutex<Answers>, ask: Ask) {
    let name = |path: &str| {
        Path::new(path)
            .file_name()
            .map_or(path.to_owned(), |n| n.to_string_lossy().into_owned())
    };
    let (result, done) = match ask {
        Ask::Search(n, query) => {
            let found = source.search(&query);
            out.lock().unwrap_or_else(|e| e.into_inner()).results = Some((n, found));
            return;
        }
        Ask::Open(path, at) => (source.open(&path, at), None),
        Ask::Play(path, second) => (source.play(&path, second), None),
        Ask::OpenFolder(path) => (source.open_folder(&path), None),
        Ask::Copy(path) => {
            let done = format!("Copied {}", name(&path));
            (source.copy(&path), Some(done))
        }
    };
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    match result {
        Ok(()) => out.done = done,
        Err(e) => out.refused = Some(e),
    }
}

/// The runner's `Control1`.
#[derive(Default)]
pub struct Runner {
    conn: Option<zbus::Connection>,
}

type Row = (String, String, f64, String, String, u32, i64);

impl Runner {
    /// Calls `method` on the runner, connecting first if there is no
    /// connection. The connection is driven by this thread while it blocks.
    fn invoke<B, R>(&mut self, method: &'static str, body: &B) -> zbus::Result<R>
    where
        B: serde::ser::Serialize + zbus::DynamicType,
        R: for<'d> zbus::wire::DynamicDeserialize<'d>,
    {
        zbus::block_on(async {
            let c = match &self.conn {
                Some(c) => c.clone(),
                None => self.conn.insert(zbus::Connection::session().await?).clone(),
            };
            zbus::Proxy::new_owned(
                c,
                dbus::names().service.clone(),
                dbus::CONTROL_PATH.to_owned(),
                dbus::CONTROL_INTERFACE.to_owned(),
            )
            .await?
            .call(method, body)
            .await
        })
    }

    /// The runner's own message for a refusal; otherwise what went wrong on
    /// the bus, after which the next call reconnects.
    fn explain(&mut self, e: zbus::Error) -> String {
        match e {
            zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("ServiceUnknown") => {
                "The search service is not installed. Enable it in vinoSearch settings under \
                 Integration."
                    .to_owned()
            }
            zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("UnknownMethod") => {
                "Restart the search service to match this version.".to_owned()
            }
            zbus::Error::MethodError(_, Some(message), _) => message,
            other => {
                self.conn = None;
                other.to_string()
            }
        }
    }
}

impl Source for Runner {
    /// A runner from before `Prepare` loads the model at the first search.
    fn prepare(&mut self) {
        let _: zbus::Result<()> = self.invoke("Prepare", &());
    }

    fn search(&mut self, query: &str) -> Result<Vec<Found>, String> {
        let rows: zbus::Result<Vec<Row>> = self.invoke("Search", &(query, results::MAX));
        let rows = rows.map_err(|e| self.explain(e))?;
        Ok(rows
            .into_iter()
            .map(|(path, kind, score, snippet, unit, at, mtime)| Found {
                path,
                kind: match kind.as_str() {
                    results::TEXT => Kind::Text,
                    results::DOCUMENT => Kind::Document,
                    results::CODE => Kind::Code,
                    results::SESSION => Kind::Session,
                    results::MEDIA => Kind::Media,
                    _ => Kind::Image,
                },
                score,
                snippet,
                unit,
                at,
                mtime,
            })
            .collect())
    }

    fn roots(&mut self) -> Result<Vec<String>, String> {
        let map: zbus::Result<std::collections::HashMap<String, OwnedVariant>> =
            self.invoke("Status", &());
        let map = map.map_err(|e| self.explain(e))?;
        Ok(match map.get(status::ROOTS).map(|v| &**v) {
            Some(Variant::Array(a)) => a
                .iter()
                .filter_map(|v| match v {
                    Variant::Str(s) => Some(s.to_string()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        })
    }

    fn open(&mut self, path: &str, at: u32) -> Result<(), String> {
        let done: zbus::Result<()> = self.invoke("Open", &(path, at));
        done.map_err(|e| self.explain(e))
    }

    fn play(&mut self, path: &str, second: u32) -> Result<(), String> {
        let done: zbus::Result<()> = self.invoke("Play", &(path, second));
        done.map_err(|e| self.explain(e))
    }

    fn open_folder(&mut self, path: &str) -> Result<(), String> {
        let done: zbus::Result<()> = self.invoke("OpenFolder", &(path,));
        done.map_err(|e| self.explain(e))
    }

    /// As a `text/uri-list`, which file managers paste as the file. egui's
    /// clipboard only takes text, so through wl-copy: the window is Wayland
    /// only. The Flatpak has no wl-copy of its own, so there the host's.
    fn copy(&mut self, path: &str) -> Result<(), String> {
        let uri = format!("{}\r\n", super::thumbs::file_uri(Path::new(path)));
        let sandboxed = vinosearch_shared::sandbox::flatpak_id().is_some();
        let argv = copy_argv(sandboxed, &uri);
        let status = std::process::Command::new(argv[0])
            .args(&argv[1..])
            .status()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    "Copying files requires wl-copy (from the wl-clipboard package).".to_owned()
                }
                _ => format!("wl-copy: {e}"),
            })?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("wl-copy failed ({status})"))
        }
    }
}

/// The command that puts `uri` on the clipboard as a file.
fn copy_argv(sandboxed: bool, uri: &str) -> Vec<&str> {
    let host: &[&str] = if sandboxed {
        &["flatpak-spawn", "--host"]
    } else {
        &[]
    };
    [host, &["wl-copy", "--type", "text/uri-list", uri]].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_copied_by_wl_copy_the_hosts_from_the_flatpak() {
        let uri = "file:///a\r\n";
        assert_eq!(
            copy_argv(false, uri),
            ["wl-copy", "--type", "text/uri-list", uri]
        );
        assert_eq!(
            copy_argv(true, uri),
            [
                "flatpak-spawn",
                "--host",
                "wl-copy",
                "--type",
                "text/uri-list",
                uri
            ]
        );
    }
}

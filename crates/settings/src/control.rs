//! The runner's `dev.vinosearch.Control1`, from a thread of its own so a slow
//! D-Bus activation never stalls a frame. It polls `Status` every second and
//! runs whatever the window asks for in between.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use vino_ui::eframe::egui;
use vinosearch_shared::dbus::{self, status};
use zbus::{OwnedVariant, Variant};

const POLL: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub model_loaded: bool,
    pub indexing: bool,
    pub paused: bool,
    /// Why indexing is held for power: a `dbus::hold` value, or empty.
    pub power_hold: String,
    pub indexed_files: u64,
    pub device: String,
    pub files: i64,
    pub chunks: i64,
    /// Per format: a file counts under its chunks' kind.
    pub text_files: i64,
    pub text_chunks: i64,
    pub document_files: i64,
    pub document_chunks: i64,
    pub image_files: i64,
    pub code_files: i64,
    pub code_chunks: i64,
    pub session_files: i64,
    pub session_chunks: i64,
    /// Sessions not read: a newer format, or broken.
    pub sessions_unread: i64,
    /// Audio and video, and whether the service has ffmpeg for them.
    pub media_files: i64,
    pub media_chunks: i64,
    /// True when the service doesn't say, as one from before the key doesn't
    /// (pinned by `tests::an_older_service_without_the_newer_keys_raises_no_warning`).
    pub ffmpeg: bool,
    pub roots: Vec<String>,
    pub model_present: bool,
    /// What images and media each need besides the text model. A service
    /// from before the key reports the vision encoder in `model_present`
    /// (pinned by `tests::an_older_service_without_the_newer_keys_raises_no_warning`
    /// and `tests::a_service_that_sends_the_newer_keys_is_believed`).
    pub images_model_present: bool,
    pub media_model_present: bool,
    pub fetching: bool,
    pub fetch_done: u64,
    pub fetch_total: u64,
    pub fetch_error: String,
    pub index_bytes: u64,
    pub model_bytes: u64,
    pub cache_bytes: u64,
    /// Unix seconds; 0 for not since the runner started.
    pub last_checked: u64,
    pub last_indexed: u64,
    /// Why files are being indexed again after a start; empty otherwise.
    pub model_changed: String,
    /// Photos skipped because no HEIF decoder is installed.
    pub no_decoder: i64,
    /// The indexing job is the rest of a long document.
    pub indexing_rest: bool,
    /// Documents indexed in part so far, the next in line first.
    pub partial: Vec<Partial>,
    /// Audio and video files waiting for a charger.
    pub media_waiting_for_ac: u64,
    /// Each root's last walk; None from a service older than the key, which can't say when a
    /// Re-index is done.
    pub walks: Option<Vec<Walk>>,
    /// The index on disk is encrypted.
    pub encrypted: bool,
    /// What its key is sealed with: a `dbus::seal` value, or empty.
    pub seal: String,
    /// systemd can seal a key to a TPM here.
    pub tpm: bool,
    /// Why the last change to encryption was refused or failed.
    pub encryption_error: String,
    /// Why the index was rebuilt from the files at the runner's start.
    pub seal_broken: String,
    /// Why the index's key can't be had yet (a locked keyring); empty
    /// otherwise.
    pub seal_waiting: String,
    /// What a new key is sealed with here: a `dbus::seal` value, or empty
    /// from a runner older than the keyring.
    pub new_seal: String,
}

/// A long document with only some of its parts indexed so far.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Partial {
    pub path: String,
    /// "page", "slide", "chapter" or "part".
    pub unit: String,
    pub done: u64,
    pub total: u64,
}

/// A root's last walk: what Re-index found, or why it failed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Walk {
    pub root: String,
    pub found: u64,
    /// Grows with every walk, so a new one is told from the last.
    pub seq: u64,
    pub error: String,
}

impl Status {
    /// The last walk of `root`, if any; None too from a service that doesn't say.
    pub fn walk(&self, root: &str) -> Option<&Walk> {
        self.walks.as_ref()?.iter().find(|w| w.root == root)
    }

    fn parse(map: &HashMap<String, OwnedVariant>) -> Self {
        let get = |key: &str| map.get(key).map(|v| &**v);
        let flag = |key| matches!(get(key), Some(Variant::Bool(true)));
        let unsigned = |key| match get(key) {
            Some(Variant::U64(n)) => *n,
            _ => 0,
        };
        let signed = |key| match get(key) {
            Some(Variant::I64(n)) => *n,
            _ => 0,
        };
        let text = |key| match get(key) {
            Some(Variant::Str(s)) => s.to_string(),
            _ => String::new(),
        };
        let roots = match get(status::ROOTS) {
            Some(Variant::Array(a)) => a
                .iter()
                .filter_map(|v| match v {
                    Variant::Str(s) => Some(s.to_string()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let partial = match get(status::PARTIAL) {
            Some(Variant::Array(a)) => a
                .iter()
                .filter_map(|v| match v {
                    Variant::Structure(s) => match s.fields() {
                        [
                            Variant::Str(path),
                            Variant::Str(unit),
                            Variant::U64(done),
                            Variant::U64(total),
                        ] => Some(Partial {
                            path: path.to_string(),
                            unit: unit.to_string(),
                            done: *done,
                            total: *total,
                        }),
                        _ => None,
                    },
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let walks = match get(status::WALKS) {
            Some(Variant::Array(a)) => Some(
                a.iter()
                    .filter_map(|v| match v {
                        Variant::Structure(s) => match s.fields() {
                            [
                                Variant::Str(root),
                                Variant::U64(found),
                                Variant::U64(seq),
                                Variant::Str(error),
                            ] => Some(Walk {
                                root: root.to_string(),
                                found: *found,
                                seq: *seq,
                                error: error.to_string(),
                            }),
                            _ => None,
                        },
                        _ => None,
                    })
                    .collect(),
            ),
            _ => None,
        };
        Status {
            model_loaded: flag(status::MODEL_LOADED),
            indexing: flag(status::INDEXING),
            paused: flag(status::PAUSED),
            power_hold: text(status::POWER_HOLD),
            indexed_files: unsigned(status::INDEXED_FILES),
            device: text(status::DEVICE),
            files: signed(status::FILES),
            chunks: signed(status::CHUNKS),
            text_files: signed(status::TEXT_FILES),
            text_chunks: signed(status::TEXT_CHUNKS),
            document_files: signed(status::DOCUMENT_FILES),
            document_chunks: signed(status::DOCUMENT_CHUNKS),
            image_files: signed(status::IMAGE_FILES),
            code_files: signed(status::CODE_FILES),
            code_chunks: signed(status::CODE_CHUNKS),
            session_files: signed(status::SESSION_FILES),
            session_chunks: signed(status::SESSION_CHUNKS),
            sessions_unread: signed(status::SESSIONS_UNREAD),
            media_files: signed(status::MEDIA_FILES),
            media_chunks: signed(status::MEDIA_CHUNKS),
            ffmpeg: !matches!(get(status::FFMPEG), Some(Variant::Bool(false))),
            roots,
            model_present: flag(status::MODEL_PRESENT),
            images_model_present: match get(status::IMAGES_MODEL_PRESENT) {
                Some(Variant::Bool(b)) => *b,
                _ => flag(status::MODEL_PRESENT),
            },
            media_model_present: flag(status::MEDIA_MODEL_PRESENT),
            fetching: flag(status::FETCHING),
            fetch_done: unsigned(status::FETCH_DONE),
            fetch_total: unsigned(status::FETCH_TOTAL),
            fetch_error: text(status::FETCH_ERROR),
            index_bytes: unsigned(status::INDEX_BYTES),
            model_bytes: unsigned(status::MODEL_BYTES),
            cache_bytes: unsigned(status::CACHE_BYTES),
            last_checked: unsigned(status::LAST_CHECKED),
            last_indexed: unsigned(status::LAST_INDEXED),
            model_changed: text(status::MODEL_CHANGED),
            no_decoder: signed(status::NO_DECODER),
            indexing_rest: flag(status::INDEXING_REST),
            partial,
            media_waiting_for_ac: unsigned(status::MEDIA_WAITING_FOR_AC),
            walks,
            encrypted: flag(status::ENCRYPTED),
            seal: text(status::SEAL),
            tpm: flag(status::TPM),
            encryption_error: text(status::ENCRYPTION_ERROR),
            seal_broken: text(status::SEAL_BROKEN),
            seal_waiting: text(status::SEAL_WAITING),
            new_seal: text(status::NEW_SEAL),
        }
    }
}

#[derive(Clone, Debug)]
pub enum Request {
    Reindex(String),
    Forget(String),
    Unload,
    FetchModel,
    DeleteModel,
    ClearCache,
    CheckNow,
    PauseIndexing,
    ResumeIndexing,
    /// Answered in `Shared::largest`.
    LargestFolders(u32),
    /// Apply the config file's `encryption` now.
    ApplyEncryption,
    Rekey,
}

#[derive(Clone, Debug, Default)]
pub struct Shared {
    /// None until the first answer; Err while the runner can't be reached.
    pub status: Option<Result<Status, String>>,
    /// Why the last request failed, until the window clears it.
    pub refused: Option<String>,
    /// The last `LargestFolders` answer: (path, chunks), biggest first.
    pub largest: Option<Vec<(String, u64)>>,
}

pub struct Link {
    requests: Sender<Request>,
    pub shared: Arc<Mutex<Shared>>,
}

impl Link {
    pub fn start(ctx: &egui::Context) -> Self {
        let (requests, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let out = Arc::clone(&shared);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut conn: Option<zbus::Connection> = None;
            loop {
                let request = match rx.recv_timeout(POLL) {
                    Ok(r) => Some(r),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                match request {
                    Some(Request::LargestFolders(limit)) => {
                        let answer = invoke(&mut conn, "LargestFolders", &(limit,))
                            .map_err(|e| explain(&mut conn, e));
                        let mut shared = out.lock().unwrap_or_else(|e| e.into_inner());
                        match answer {
                            Ok(folders) => shared.largest = Some(folders),
                            Err(e) => shared.refused = Some(e),
                        }
                        ctx.request_repaint();
                    }
                    Some(request) => {
                        if let Err(e) = call(&mut conn, &request) {
                            out.lock().unwrap_or_else(|e| e.into_inner()).refused = Some(e);
                        }
                    }
                    None => {}
                }
                let answer = status_of(&mut conn);
                let mut shared = out.lock().unwrap_or_else(|e| e.into_inner());
                if shared.status.as_ref() != Some(&answer) {
                    shared.status = Some(answer);
                    ctx.request_repaint();
                } else if shared.refused.is_some() {
                    ctx.request_repaint();
                }
            }
        });
        Link { requests, shared }
    }

    /// No thread and no bus: what the window asks for lands on the receiver.
    #[cfg(test)]
    pub fn detached() -> (Self, mpsc::Receiver<Request>) {
        let (requests, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        (Link { requests, shared }, rx)
    }

    /// Fails only once the thread has stopped, which it does with the window.
    pub fn send(&self, request: Request) {
        let _ = self.requests.send(request);
    }
}

/// Calls `method` on the runner, connecting first if there is no connection.
/// The connection is driven by this thread while it blocks here.
fn invoke<B, R>(
    conn: &mut Option<zbus::Connection>,
    method: &'static str,
    body: &B,
) -> zbus::Result<R>
where
    B: serde::ser::Serialize + zbus::DynamicType,
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    zbus::block_on(async {
        let c = match conn {
            Some(c) => c.clone(),
            None => conn.insert(zbus::Connection::session().await?).clone(),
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

fn status_of(conn: &mut Option<zbus::Connection>) -> Result<Status, String> {
    let map: HashMap<String, OwnedVariant> =
        invoke(conn, "Status", &()).map_err(|e| explain(conn, e))?;
    Ok(Status::parse(&map))
}

fn call(conn: &mut Option<zbus::Connection>, request: &Request) -> Result<(), String> {
    let result = match request {
        Request::Reindex(path) => invoke::<_, ()>(conn, "Reindex", &(path,)),
        Request::Forget(path) => invoke(conn, "Forget", &(path,)),
        Request::Unload => invoke(conn, "Unload", &()),
        Request::FetchModel => invoke(conn, "FetchModel", &()),
        Request::DeleteModel => invoke(conn, "DeleteModel", &()),
        Request::ClearCache => invoke(conn, "ClearCache", &()),
        Request::CheckNow => invoke(conn, "CheckNow", &()),
        Request::PauseIndexing => invoke(conn, "PauseIndexing", &()),
        Request::ResumeIndexing => invoke(conn, "ResumeIndexing", &()),
        Request::ApplyEncryption => invoke(conn, "ApplyEncryption", &()),
        Request::Rekey => invoke(conn, "Rekey", &()),
        Request::LargestFolders(_) => unreachable!("answered in the loop"),
    };
    result.map_err(|e| explain(conn, e))
}

/// What a call answers when nothing owns or can start the service's name.
pub const NOT_INSTALLED: &str =
    "The search service is not installed. Enable it on the Integration page.";

/// The runner's own message for a refusal; otherwise what went wrong on the
/// bus, after which the next call reconnects.
fn explain(conn: &mut Option<zbus::Connection>, e: zbus::Error) -> String {
    match e {
        zbus::Error::MethodError(name, _, _) if name.as_str().ends_with("ServiceUnknown") => {
            NOT_INSTALLED.to_owned()
        }
        zbus::Error::MethodError(_, Some(message), _) => message,
        other => {
            *conn = None;
            other.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::Array;

    fn from_an_older_service() -> HashMap<String, OwnedVariant> {
        let mut map = HashMap::new();
        map.insert(
            status::MODEL_PRESENT.to_owned(),
            OwnedVariant::try_from(Variant::Bool(true)).unwrap(),
        );
        map
    }

    #[test]
    fn an_older_service_without_the_newer_keys_raises_no_warning() {
        let old = Status::parse(&from_an_older_service());
        assert!(old.images_model_present && old.ffmpeg);
        assert!(!old.media_model_present);
        assert!(old.walks.is_none(), "can't say when a Re-index is done");
    }

    #[test]
    fn walks_are_read_as_the_service_sends_them() {
        let mut map = HashMap::new();
        let walks = vec![
            ("/srv/notes".to_owned(), 3u64, 7u64, String::new()),
            ("/srv/gone".to_owned(), 0, 8, "no such folder".to_owned()),
        ];
        map.insert(
            status::WALKS.to_owned(),
            OwnedVariant::try_from(Variant::from(walks)).unwrap(),
        );
        let s = Status::parse(&map);
        assert_eq!(
            s.walk("/srv/notes"),
            Some(&Walk {
                root: "/srv/notes".into(),
                found: 3,
                seq: 7,
                error: String::new(),
            })
        );
        assert_eq!(s.walk("/srv/gone").unwrap().error, "no such folder");
        assert!(s.walk("/srv/photos").is_none());
    }

    #[test]
    fn a_service_that_sends_the_newer_keys_is_believed() {
        let mut map = from_an_older_service();
        for key in [status::IMAGES_MODEL_PRESENT, status::FFMPEG] {
            map.insert(
                key.to_owned(),
                OwnedVariant::try_from(Variant::Bool(false)).unwrap(),
            );
        }
        let new = Status::parse(&map);
        assert!(!new.images_model_present && !new.ffmpeg);
    }

    #[test]
    fn status_reads_every_key_and_tolerates_missing_ones() {
        let mut map = HashMap::new();
        let mut put = |k: &str, v: Variant<'static>| {
            map.insert(k.to_owned(), OwnedVariant::try_from(v).unwrap());
        };
        put(status::INDEXING, Variant::Bool(true));
        put(status::FILES, Variant::I64(4395));
        put(status::IMAGE_FILES, Variant::I64(12));
        put(status::INDEXED_FILES, Variant::U64(1709));
        put(status::DEVICE, Variant::from("NPU"));
        put(
            status::ROOTS,
            Variant::Array(Array::from(vec!["/home/u", "/home/u/Development"])),
        );
        let s = Status::parse(&map);
        assert!(s.indexing);
        assert!(!s.model_loaded);
        assert_eq!(s.files, 4395);
        assert_eq!(s.indexed_files, 1709);
        assert_eq!(s.device, "NPU");
        assert_eq!(s.roots, ["/home/u", "/home/u/Development"]);
        assert_eq!(s.chunks, 0);
        assert_eq!(s.image_files, 12);
        assert_eq!(s.text_files, 0);
        assert!(s.partial.is_empty());
        assert!(!s.encrypted && !s.tpm);
        assert_eq!(s.seal, "");
    }

    #[test]
    fn status_reads_encryption() {
        let mut map = HashMap::new();
        map.insert(status::ENCRYPTED.to_owned(), OwnedVariant::from(true));
        map.insert(status::TPM.to_owned(), OwnedVariant::from(true));
        for (k, v) in [
            (status::SEAL, "tpm"),
            (status::ENCRYPTION_ERROR, ""),
            (status::SEAL_BROKEN, "the TPM was cleared"),
            (status::SEAL_WAITING, "the keyring is locked"),
            (status::NEW_SEAL, "keyring"),
        ] {
            map.insert(
                k.to_owned(),
                OwnedVariant::try_from(Variant::from(v)).unwrap(),
            );
        }
        let s = Status::parse(&map);
        assert!(s.encrypted && s.tpm);
        assert_eq!(s.seal, "tpm");
        assert_eq!(s.seal_broken, "the TPM was cleared");
        assert_eq!(s.seal_waiting, "the keyring is locked");
        assert_eq!(s.new_seal, "keyring");
    }

    #[test]
    fn status_reads_documents_indexed_in_part() {
        let partial = vec![
            ("/b/book.pdf".to_owned(), "page".to_owned(), 120u64, 640u64),
            ("/b/notes.txt".to_owned(), "part".to_owned(), 30, 400),
        ];
        let mut map = HashMap::new();
        map.insert(
            status::PARTIAL.to_owned(),
            OwnedVariant::try_from(Variant::from(partial)).unwrap(),
        );
        map.insert(status::INDEXING_REST.to_owned(), OwnedVariant::from(true));
        let s = Status::parse(&map);
        assert!(s.indexing_rest);
        assert_eq!(
            s.partial,
            [
                Partial {
                    path: "/b/book.pdf".into(),
                    unit: "page".into(),
                    done: 120,
                    total: 640,
                },
                Partial {
                    path: "/b/notes.txt".into(),
                    unit: "part".into(),
                    done: 30,
                    total: 400,
                },
            ]
        );
    }
}

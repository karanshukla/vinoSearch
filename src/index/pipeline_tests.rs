//! `index`, `index_file` and `index_rest` end to end on a temporary tree and
//! database, through `FakeEmbed`: what gets embedded, skipped, removed and
//! resumed. No OpenVINO or model.

use super::test_support::Scratch;
use super::*;
use crate::ml::embed::FakeEmbed;
use std::os::unix::fs::symlink;
use std::time::{Duration, SystemTime};

/// A scratch directory with the tree to index in `root/` and the index
/// beside it.
struct Tree(Scratch);

impl Tree {
    fn new(name: &str) -> Self {
        let dir = Scratch::new(&format!("pipeline-{name}"));
        fs::create_dir_all(dir.join("root")).unwrap();
        Tree(dir)
    }

    fn root(&self) -> PathBuf {
        self.0.join("root")
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let p = self.root().join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, text).unwrap();
        p
    }

    fn db(&self) -> Connection {
        self.0.db()
    }
}

fn run(conn: &mut Connection, emb: &mut FakeEmbed, root: &Path) -> Stats {
    index(
        conn,
        emb,
        root,
        &Excludes::default(),
        &FileTypes::default(),
        &mut |_, _, _| Ok(()),
    )
    .unwrap()
}

fn paths(conn: &Connection) -> Vec<String> {
    conn.prepare("SELECT path FROM files ORDER BY path")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn top(conn: &Connection, query: &str) -> String {
    let vectors = Vectors::load(conn).unwrap();
    let q = FakeEmbed::vector(query);
    search(conn, &vectors, &q, None, Kind::Text, 1).unwrap()[0]
        .path
        .clone()
}

#[test]
fn an_indexed_tree_is_searchable() {
    let t = Tree::new("search");
    let fruit = t.write("fruit.md", "apples and pears\n");
    let bread = t.write("notes/bread.txt", "banana bread with walnuts\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!((st.files_seen, st.files_embedded, st.chunks), (2, 2, 2));
    assert_eq!(emb.documents, 2);
    assert_eq!(roots(&conn).unwrap(), [t.root()]);
    assert_eq!(top(&conn, "banana walnuts"), bread.to_str().unwrap());
    assert_eq!(top(&conn, "pears"), fruit.to_str().unwrap());
}

#[test]
fn unchanged_and_touched_files_are_not_embedded_again() {
    let t = Tree::new("unchanged");
    let a = t.write("a.md", "first draft\n");
    t.write("b.md", "something else\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    run(&mut conn, &mut emb, &t.root());
    assert_eq!(emb.documents, 2);

    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!((st.files_seen, st.files_embedded), (2, 0));
    assert_eq!(emb.documents, 2);

    let later = SystemTime::now() + Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(later)
        .unwrap();
    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!(st.files_embedded, 0);
    assert_eq!(emb.documents, 2);

    fs::write(&a, "second draft, longer\n").unwrap();
    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!(st.files_embedded, 1);
    assert_eq!(emb.documents, 3);
    assert_eq!(top(&conn, "second draft"), a.to_str().unwrap());
}

#[test]
fn a_copy_shares_the_chunks_of_the_file_it_copies() {
    let t = Tree::new("copy");
    t.write("a.md", "the same words\n");
    t.write("b.md", "the same words\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!((st.files_embedded, st.duplicates), (1, 1));
    assert_eq!(emb.documents, 1);
    assert_eq!(counts(&conn).unwrap(), (2, 1));
}

#[test]
fn files_gone_from_the_tree_leave_the_index() {
    let t = Tree::new("gone");
    t.write("keep.md", "keep me\n");
    let gone = t.write("sub/gone.md", "remove me\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    run(&mut conn, &mut emb, &t.root());
    assert_eq!(paths(&conn).len(), 2);

    fs::remove_file(&gone).unwrap();
    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!(st.removed, 1);
    assert_eq!(paths(&conn), [t.root().join("keep.md").to_str().unwrap()]);
    assert_eq!(counts(&conn).unwrap(), (1, 1));
}

#[test]
fn symlinks_oversize_and_unwanted_files_are_skipped() {
    let t = Tree::new("skip");
    let outside = t.0.join("outside.md");
    fs::write(&outside, "secret outside the root\n").unwrap();
    let link = t.root().join("link.md");
    symlink(&outside, &link).unwrap();
    let big = t.write("big.rs", &"x".repeat(MAX_FILE_BYTES as usize + 1));
    t.write("photo.xcf", "not a type we index\n");
    t.write(".hidden/a.md", "hidden directory\n");
    t.write("ok.md", "indexed\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = code_on();
    let mut between = |_: &Connection, _: &mut FakeEmbed| Ok(());

    for p in [&link, &big] {
        let out = index_file(&mut conn, &mut emb, p, &types, &mut between).unwrap();
        assert!(matches!(out, Outcome::Skipped), "{}", p.display());
    }
    run(&mut conn, &mut emb, &t.root());
    assert_eq!(paths(&conn), [t.root().join("ok.md").to_str().unwrap()]);
    assert_eq!(emb.documents, 1);
}

#[test]
fn a_stop_mid_file_writes_nothing_of_it_and_the_next_run_finishes() {
    let t = Tree::new("stop");
    t.write("a.md", "alpha\n");
    t.write("b.md", "beta\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let stopped = index(
        &mut conn,
        &mut emb,
        &t.root(),
        &Excludes::default(),
        &FileTypes::default(),
        &mut |_, _, _| bail!("stop"),
    );
    assert_eq!(
        stopped.err().map(|e| e.to_string()).as_deref(),
        Some("stop")
    );
    assert_eq!(emb.documents, 1);
    assert_eq!(counts(&conn).unwrap(), (0, 0));

    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!(st.files_embedded, 2);
    assert_eq!(counts(&conn).unwrap(), (2, 2));
}

#[test]
fn a_long_text_goes_in_by_runs_of_parts() {
    let t = Tree::new("long");
    let line = format!("{}\n", "lorem ipsum dolor sit amet ".repeat(3));
    let book = t.write("book.txt", &line.repeat(1500));
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = FileTypes::default();

    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!(st.chunks, PARTS_AT_ONCE * crate::extract::PART_CHUNKS);
    let [(path, done, total)] = &partial(&conn, 10).unwrap()[..] else {
        panic!("one partial file expected");
    };
    assert_eq!(path, book.to_str().unwrap());
    assert_eq!(*done as usize, PARTS_AT_ONCE);
    assert!(*total as usize > PARTS_AT_ONCE);

    let mut runs = 0;
    while let Some(rest) = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    {
        assert!(matches!(rest, Rest::Parts { .. }));
        runs += 1;
        assert!(runs < 10);
    }
    assert!(partial(&conn, 10).unwrap().is_empty());
    let all = chunk(&fs::read_to_string(&book).unwrap()).len();
    assert_eq!(counts(&conn).unwrap(), (1, all as i64));
    assert_eq!(emb.documents, all);
}

#[test]
fn a_long_text_changed_between_runs_is_indexed_afresh() {
    let t = Tree::new("long-changed");
    let line = format!("{}\n", "lorem ipsum dolor sit amet ".repeat(3));
    let book = t.write("book.txt", &line.repeat(1500));
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    run(&mut conn, &mut emb, &t.root());
    assert_eq!(partial(&conn, 10).unwrap().len(), 1);

    fs::write(&book, "short now\n").unwrap();
    let rest = index_rest(
        &mut conn,
        &mut emb,
        &FileTypes::default(),
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(matches!(rest, Rest::Again(ref p) if p == book.to_str().unwrap()));
    assert!(partial(&conn, 10).unwrap().is_empty());
    assert_eq!(counts(&conn).unwrap(), (1, 1));
    assert_eq!(top(&conn, "short"), book.to_str().unwrap());
}

fn code_on() -> FileTypes {
    let mut formats = crate::config::Formats::default();
    formats.code.enabled = Some(true);
    FileTypes::new(&formats).unwrap()
}

fn names_of(conn: &Connection) -> Vec<String> {
    paths(conn)
        .iter()
        .map(|p| {
            Path::new(p)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

/// The kind and file name of `query`'s hits as `scope` sends it: code alone
/// with `code:`, everything else without.
fn found(conn: &Connection, query: &str) -> Vec<(Kind, String)> {
    let vectors = Vectors::load(conn).unwrap();
    let (text, kinds) = scope(query);
    let q = FakeEmbed::vector(text);
    let words = Words::find(conn, text);
    let mut out = Vec::new();
    for kind in kinds {
        for h in search(conn, &vectors, &q, words.as_ref(), *kind, 10).unwrap() {
            let name = Path::new(&h.path).file_name().unwrap();
            out.push((h.kind, name.to_string_lossy().into_owned()));
        }
    }
    out
}

/// A repo with code worth indexing (`src/config.rs`) and prose
/// (`notes.md`), beside code that is ignored, vendored, generated or holds
/// a key, checked once with code on.
fn a_checked_repo(name: &str) -> (Tree, Connection, FakeEmbed, Stats) {
    let t = Tree::new(name);
    t.write(".git/HEAD", "ref: refs/heads/main\n");
    t.write(".gitignore", "generated/\n*.local.py\n");
    t.write(
        "src/config.rs",
        "/// Parse the config file.\npub fn parse_config(path: &Path) -> Config {\n    todo!()\n}\n",
    );
    t.write("notes.md", "how to parse the config by hand\n");
    t.write("generated/schema.rs", "pub fn parse_config() {}\n");
    t.write("tweaks.local.py", "def parse_config(): pass\n");
    t.write(
        "third_party/ini/parse.c",
        "int parse_config(void) { return 0; }\n",
    );
    t.write("api.pb.go", "func ParseConfig() {}\n");
    t.write(
        "deploy.py",
        "KEY = \"\"\"-----BEGIN RSA PRIVATE KEY-----\nMIIEow\n\"\"\"\ndef parse_config(): pass\n",
    );
    t.write(
        "gen.go",
        "// Code generated by stringer. DO NOT EDIT.\npackage x\nfunc parse_config() {}\n",
    );
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let st = check(&mut conn, &mut emb, &t, &code_on());
    (t, conn, emb, st)
}

#[test]
fn code_is_indexed_apart_and_found_only_with_the_code_prefix() {
    let (_t, conn, emb, st) = a_checked_repo("code");
    assert_eq!(st.files_embedded, 2);
    assert_eq!(emb.documents, 2);
    assert_eq!(
        counts_by_kind(&conn).unwrap(),
        [(1, 1), (0, 0), (0, 0), (1, 1), (0, 0), (0, 0)]
    );
    assert_eq!(
        found(&conn, "code: parse config"),
        [(Kind::Code, "config.rs".to_owned())]
    );
    assert_eq!(
        found(&conn, "parse config"),
        [(Kind::Text, "notes.md".to_owned())]
    );
}

#[test]
fn a_filtered_code_query_finds_code_and_nothing_else() {
    let t = Tree::new("code-filter");
    t.write("retry.py", "def retry(): pass\n");
    t.write("retry.rs", "fn retry() {}\n");
    t.write("retry.md", "when to retry\n");
    let mut conn = t.db();
    check(&mut conn, &mut FakeEmbed::default(), &t, &code_on());
    let listed = |q: &str| -> Vec<String> {
        let query = Query::parse_for(&conn, q).unwrap();
        assert!(query.lists_files(), "{q}");
        let hits = list(&conn, &query.filter, 10).unwrap();
        let names = hits.iter().map(|h| Path::new(&h.path).file_name().unwrap());
        let mut names: Vec<_> = names.map(|n| n.to_string_lossy().into_owned()).collect();
        names.sort();
        names
    };
    assert_eq!(listed("code: in python"), ["retry.py"]);
    assert_eq!(listed("code: from today"), ["retry.py", "retry.rs"]);
    assert_eq!(listed("files from today"), ["retry.md"]);
}

#[test]
fn unwanted_code_is_read_once_and_kept_as_a_row_with_no_chunks() {
    let (_t, conn, _, st) = a_checked_repo("code-unwanted");
    assert_eq!(st.files_seen, 4);
    assert_eq!(
        names_of(&conn),
        ["deploy.py", "gen.go", "notes.md", "config.rs"]
    );
}

/// For opening an editor there.
#[test]
fn code_chunks_carry_their_line() {
    let (_t, conn, _, _) = a_checked_repo("code-line");
    let line: i64 = conn
        .query_row("SELECT start_line FROM chunks WHERE kind = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(line, 1);
}

#[test]
fn unchanged_code_is_not_read_again() {
    let (t, mut conn, mut emb, _) = a_checked_repo("code-again");
    let st = check(&mut conn, &mut emb, &t, &code_on());
    assert_eq!(st.files_embedded, 0);
    assert_eq!(emb.documents, 2);
}

#[test]
fn code_newly_ignored_is_stale_at_the_next_check() {
    let (t, conn, _, _) = a_checked_repo("code-ignored");
    t.write(".gitignore", "generated/\n*.local.py\nsrc/\n");
    let stale = stale(&conn, &t.root(), &Excludes::default(), &code_on()).unwrap();
    assert_eq!(stale, [t.root().join("src/config.rs")]);
}

#[test]
fn code_turned_off_leaves_the_index() {
    let (_t, conn, _, _) = a_checked_repo("code-off");
    assert_eq!(purge_types(&conn, &FileTypes::default()).unwrap(), 3);
    assert_eq!(names_of(&conn), ["notes.md"]);
}

#[test]
fn code_indexed_as_text_moves_to_its_own_kind_once() {
    let t = Tree::new("code-migrate");
    t.write("a.rs", "fn alpha() {}\n");
    t.write("b.md", "beta notes\n");
    t.write("c.py", "def gamma(): pass\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &code_on());
    as_before_code_was_a_kind(&conn, &t);
    let mut vectors = Vectors::load(&conn).unwrap();
    drop(conn);

    let conn = t.db();
    assert_eq!(names_of(&conn), ["a.rs", "b.md", "c.py"]);
    assert_eq!(
        counts_by_kind(&conn).unwrap(),
        [(1, 1), (0, 0), (0, 0), (2, 2), (0, 0), (0, 0)]
    );
    vectors.refresh(&conn).unwrap();
    let q = FakeEmbed::vector("alpha");
    assert_eq!(
        search(&conn, &vectors, &q, None, Kind::Code, 5)
            .unwrap()
            .len(),
        2,
        "vectors loaded before catch up from the log"
    );
    assert_eq!(
        search(&conn, &vectors, &q, None, Kind::Text, 5)
            .unwrap()
            .len(),
        1
    );
    conn.execute("UPDATE chunks SET kind = 0", []).unwrap();
    drop(conn);
    assert_eq!(counts_by_kind(&t.db()).unwrap()[3], (0, 0));
}

#[test]
fn a_cmake_lists_indexed_as_text_moves_to_code() {
    let t = Tree::new("cmake-migrate");
    t.write("CMakeLists.txt", "add_library(boat boat.c)\n");
    t.write("notes.txt", "about the boat\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &code_on());
    conn.execute_batch(
        "UPDATE chunks SET kind = 0;
         DELETE FROM meta WHERE key = 'kind.code.by_name';
         INSERT INTO meta (key, value) VALUES ('kind.code', '1');",
    )
    .unwrap();
    drop(conn);

    let conn = t.db();
    assert_eq!(
        found(&conn, "code: boat"),
        [(Kind::Code, "CMakeLists.txt".to_owned())]
    );
    assert_eq!(found(&conn, "boat"), [(Kind::Text, "notes.txt".to_owned())]);
}

#[test]
fn a_dockerfile_is_found_unless_it_holds_a_token() {
    let t = Tree::new("dockerfile");
    t.write("app/Dockerfile", "FROM debian\nRUN apt install ffmpeg\n");
    t.write(
        "leaky/Dockerfile",
        &format!("FROM debian\nENV GITHUB_TOKEN=ghp_{}\n", "a1B2".repeat(9)),
    );
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &code_on());
    assert_eq!(
        found(&conn, "code: ffmpeg"),
        [(Kind::Code, "Dockerfile".to_owned())]
    );
    assert_eq!(emb.documents, 1, "the one with a token is not embedded");
}

/// Every chunk text, as an index from before code was a kind of its own
/// has them, and a file holding a key among them.
fn as_before_code_was_a_kind(conn: &Connection, t: &Tree) {
    let key = t.root().join("key.py");
    conn.execute(
        "INSERT INTO files (path, mtime, size, sha256) VALUES (?1, 0, 0, x'01')",
        [key.to_str().unwrap()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO chunks (file_id, start_line, text, embedding, kind)
         VALUES (last_insert_rowid(), 1, 'K = ''-----BEGIN EC PRIVATE KEY-----''', x'00', 0)",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "UPDATE chunks SET kind = 0; DELETE FROM meta WHERE key = 'kind.code.by_name';",
    )
    .unwrap();
}

const SESSION_V1: &str = "vinowhisper-session/1";

fn sessions_on() -> FileTypes {
    FileTypes::default().with_sessions(true, None)
}

/// (transcript, summary) chunks of `path`.
fn session_parts(conn: &Connection, path: &Path) -> (i64, i64) {
    conn.query_row(
        "SELECT coalesce(sum(c.start_line < ?2), 0), coalesce(sum(c.start_line >= ?2), 0)
         FROM chunks c JOIN files f ON f.id = c.file_id WHERE f.path = ?1",
        params![
            path.to_str().unwrap(),
            crate::extract::session::SUMMARY_LINES as i64
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .unwrap()
}

#[test]
fn a_session_is_one_file_of_two_parts_that_comes_and_goes_whole() {
    use crate::extract::session::tests::bundle;
    let t = Tree::new("session");
    let path = t.root().join("2026-10-27-140512.vwsession");
    fs::write(&path, bundle(None, SESSION_V1)).unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = sessions_on();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(session_parts(&conn, &path), (1, 0));
    assert_eq!(counts_by_kind(&conn).unwrap()[4], (1, 1));
    assert!(
        found(&conn, "quarterly budget")
            .contains(&(Kind::Session, "2026-10-27-140512.vwsession".to_owned())),
        "searched with everything else, not behind a prefix"
    );

    add_the_summary_as_vinowhisper_does(&t, &path);
    let out = index_file(&mut conn, &mut emb, &path, &types, &mut |_, _| Ok(())).unwrap();
    assert!(matches!(out, Outcome::Embedded(2)));
    assert_eq!(session_parts(&conn, &path), (1, 1));

    fs::remove_file(&path).unwrap();
    index_file(&mut conn, &mut emb, &path, &types, &mut |_, _| Ok(())).unwrap();
    assert_eq!(session_parts(&conn, &path), (0, 0));
    assert!(paths(&conn).is_empty());
}

/// A new bundle renamed over the old one, which the watcher hands over as a
/// changed path.
fn add_the_summary_as_vinowhisper_does(t: &Tree, path: &Path) {
    use crate::extract::session::tests::{SUMMARY_TEXT, bundle};
    let tmp = t.root().join(format!(
        ".{}.k3j.tmp",
        path.file_name().unwrap().to_str().unwrap()
    ));
    fs::write(&tmp, bundle(Some(SUMMARY_TEXT), SESSION_V1)).unwrap();
    fs::rename(&tmp, path).unwrap();
}

#[test]
fn a_session_of_an_unknown_format_is_kept_unread_and_counted() {
    use crate::extract::session::tests::{SUMMARY_TEXT, bundle};
    let t = Tree::new("session-v2");
    let path = t.root().join("new.vwsession");
    fs::write(&path, bundle(Some(SUMMARY_TEXT), "vinowhisper-session/2")).unwrap();
    t.write("old.vwsession", "not a zip at all");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &sessions_on());
    assert_eq!(emb.documents, 0);
    assert_eq!(names_of(&conn), ["new.vwsession", "old.vwsession"]);
    assert_eq!(unread_sessions(&conn).unwrap(), 2);
    assert_eq!(purge_types(&conn, &FileTypes::default()).unwrap(), 2);
}

/// As test fixtures sit in several repos.
#[test]
fn a_copy_of_a_session_is_not_unread() {
    use crate::extract::session::tests::bundle;
    let t = Tree::new("session-copy");
    let b = bundle(None, SESSION_V1);
    for name in ["a/s.vwsession", "b/s.vwsession", "c/s.vwsession"] {
        let p = t.root().join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, &b).unwrap();
    }
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &sessions_on());
    assert_eq!(paths(&conn).len(), 3);
    assert_eq!(unread_sessions(&conn).unwrap(), 0);
}

/// Media on, as if ffmpeg were installed, held to `max_seconds`.
fn media_on(max_seconds: Option<f64>) -> FileTypes {
    FileTypes::default().with_media(true, max_seconds)
}

/// 330 s of tiny video, red until 200 s then blue, under a tone silent from
/// 100 to 110 s. None without ffmpeg.
fn film(t: &Tree, name: &str) -> Option<PathBuf> {
    if !crate::extract::media::ffmpeg() {
        eprintln!("no ffmpeg; skipped");
        return None;
    }
    let path = t.root().join(name);
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(["-f", "lavfi", "-i", "color=red:s=64x48:r=2:d=200"])
        .args(["-f", "lavfi", "-i", "color=blue:s=64x48:r=2:d=130"])
        .args(["-f", "lavfi", "-i", "sine=f=440:r=16000:d=330"])
        .args(["-filter_complex"])
        .arg("[0:v][1:v]concat=n=2:v=1:a=0[v];[2:a]volume='if(between(t,100,110),0,0.5)':eval=frame[a]")
        .args(["-map", "[v]", "-map", "[a]", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .args(["-c:a", "aac"])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    Some(path)
}

/// (track, second) of every chunk of `path`, in order.
fn media_chunks(conn: &Connection, path: &Path) -> Vec<(crate::extract::media::Track, i64)> {
    conn.prepare(
        "SELECT c.start_line FROM chunks c JOIN files f ON f.id = c.file_id
         WHERE f.path = ?1 AND c.kind = 5 ORDER BY c.start_line",
    )
    .unwrap()
    .query_map([path.to_str().unwrap()], |r| r.get::<_, i64>(0))
    .unwrap()
    .map(|n| crate::extract::media::Track::of(n.unwrap()))
    .collect()
}

#[test]
fn media_goes_in_by_slices_from_index_rest() {
    use crate::extract::media::Track;
    let t = Tree::new("media");
    let Some(path) = film(&t, "walk.mp4") else {
        return;
    };
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let st = check(&mut conn, &mut emb, &t, &types);
    assert_eq!((st.files_embedded, st.chunks), (1, 0));
    assert_eq!(partial(&conn, 10).unwrap()[0].2, 330);
    assert!(!has_partial(&conn, false).unwrap());
    assert!(has_partial(&conn, true).unwrap());

    let mut n = 0;
    let stopped = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| {
            n += 1;
            if n == 3 { bail!("stop") } else { Ok(()) }
        },
    );
    assert!(stopped.is_err());
    assert!(
        media_chunks(&conn, &path).is_empty(),
        "a stop mid-slice keeps nothing of it"
    );
    assert_eq!(partial(&conn, 10).unwrap()[0].1, 0);

    let first = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(
        matches!(
            first,
            Rest::Parts {
                done: 300,
                total: 330,
                ..
            }
        ),
        "{first:?}"
    );
    let rest = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(
        matches!(
            rest,
            Rest::Parts {
                done: 330,
                total: 330,
                ..
            }
        ),
        "{rest:?}"
    );
    assert!(!has_partial(&conn, true).unwrap());

    let chunks = media_chunks(&conn, &path);
    let sound: Vec<i64> = chunks
        .iter()
        .filter(|c| c.0 == Track::Sound)
        .map(|c| c.1)
        .collect();
    let picture: Vec<i64> = chunks
        .iter()
        .filter(|c| c.0 == Track::Picture)
        .map(|c| c.1)
        .collect();
    let every_5_s_but_the_silent_window: Vec<i64> =
        (0..65).map(|i| i * 5).filter(|&s| s != 100).collect();
    assert_eq!(sound, every_5_s_but_the_silent_window);
    let every_30_s_the_cut_to_blue_and_the_second_slices_first =
        [0, 30, 60, 90, 120, 150, 180, 200, 230, 260, 290, 300];
    assert_eq!(
        picture,
        every_30_s_the_cut_to_blue_and_the_second_slices_first
    );
    let thrown_away_by_the_stop = 3;
    assert_eq!(
        (emb.audio - thrown_away_by_the_stop, emb.images),
        (sound.len(), picture.len())
    );

    let moved = t.root().join("trips/walk.mp4");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&path, &moved).unwrap();
    let embedded = (emb.audio, emb.images);
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!((emb.audio, emb.images), embedded);
    assert_eq!(media_chunks(&conn, &moved), chunks);
    assert!(!has_partial(&conn, true).unwrap());

    fs::remove_file(&moved).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(counts(&conn).unwrap(), (0, 0));
}

#[test]
fn media_waits_for_documents() {
    let t = Tree::new("media-order");
    let Some(_) = film(&t, "walk.mp4") else {
        return;
    };
    let line = format!("{}\n", "lorem ipsum dolor sit amet ".repeat(3));
    let book = t.write("book.txt", &line.repeat(1500));
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = media_on(None);
    check(&mut conn, &mut emb, &t, &types);
    assert!(has_partial(&conn, false).unwrap());
    let next = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(
        matches!(next, Rest::Parts { ref path, .. } if path == book.to_str().unwrap()),
        "the book goes first, whichever id it has"
    );
}

#[test]
fn media_over_the_longest_allowed_is_a_row_with_no_chunks_and_nothing_waiting() {
    let t = Tree::new("media-long");
    let Some(path) = film(&t, "walk.mp4") else {
        return;
    };
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let st = check(&mut conn, &mut emb, &t, &media_on(Some(60.0)));
    assert_eq!(st.files_embedded, 0);
    assert!(partial(&conn, 10).unwrap().is_empty());
    assert!(is_indexed(&conn, path.to_str().unwrap()).unwrap());
}

/// One check of `t`'s root under `types`.
fn check(conn: &mut Connection, emb: &mut FakeEmbed, t: &Tree, types: &FileTypes) -> Stats {
    index(
        conn,
        emb,
        &t.root(),
        &Excludes::default(),
        types,
        &mut |_, _, _| Ok(()),
    )
    .unwrap()
}

/// `seconds` of a tone as a WAV, whose length ffprobe gives exactly. None
/// without ffmpeg.
fn tone(t: &Tree, name: &str, hz: u32, seconds: u32) -> Option<PathBuf> {
    if !crate::extract::media::ffmpeg() {
        eprintln!("no ffmpeg; skipped");
        return None;
    }
    let path = t.root().join(name);
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("sine=f={hz}:r=16000:d={seconds}"))
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    Some(path)
}

/// The next slice of whatever waits, which must not fail.
fn slice(conn: &mut Connection, emb: &mut FakeEmbed, types: &FileTypes) -> Option<Rest> {
    index_rest(conn, emb, types, &mut ReadAhead::default(), &mut |_, _| {
        Ok(())
    })
    .unwrap()
}

#[test]
fn copies_of_a_recording_wait_as_one_and_either_can_go() {
    let t = Tree::new("media-copies");
    let Some(a) = tone(&t, "a.wav", 440, 330) else {
        return;
    };
    let b = t.root().join("b.wav");
    fs::copy(&a, &b).unwrap();
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let key = |p: &Path| p.to_str().unwrap().to_owned();

    let st = check(&mut conn, &mut emb, &t, &types);
    assert_eq!(
        (st.files_embedded, st.duplicates),
        (1, 1),
        "found before either is embedded, one waits and the other is its copy"
    );
    assert_eq!(partial(&conn, 10).unwrap().len(), 1);

    assert_eq!(purge_types(&conn, &FileTypes::default()).unwrap(), 2);
    assert!(!has_partial(&conn, true).unwrap());
    let st = check(&mut conn, &mut emb, &t, &types);
    assert_eq!(
        (st.files_embedded, st.duplicates),
        (1, 1),
        "turned off and on again, as before"
    );

    let first = PathBuf::from(&partial(&conn, 10).unwrap()[0].0);
    let second = if first == a { b.clone() } else { a.clone() };
    fs::remove_file(&first).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(
        partial(&conn, 10).unwrap(),
        [(key(&second), 0, 330)],
        "the one waiting deleted, its copy waits in its place"
    );

    fs::copy(&second, &first).unwrap();
    assert_eq!(check(&mut conn, &mut emb, &t, &types).duplicates, 1);
    slice(&mut conn, &mut emb, &types).unwrap();
    let had = media_chunks(&conn, &second);
    assert_eq!(had.len(), 60);
    fs::remove_file(&second).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(
        partial(&conn, 10).unwrap(),
        [(key(&first), 300, 330)],
        "deleted after its first slice, the copy carries on from there"
    );
    assert_eq!(media_chunks(&conn, &first), had);
    slice(&mut conn, &mut emb, &types).unwrap();
    assert!(!has_partial(&conn, true).unwrap());
    let whole = media_chunks(&conn, &first);
    assert_eq!(whole.len(), 65);
    assert_eq!(emb.audio, 65);

    fs::copy(&first, &second).unwrap();
    assert_eq!(check(&mut conn, &mut emb, &t, &types).duplicates, 1);
    fs::remove_file(&first).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(
        media_chunks(&conn, &second),
        whole,
        "both whole and one deleted, the other holds each chunk once"
    );
    fs::copy(&second, &first).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    fs::remove_file(&first).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(
        media_chunks(&conn, &second),
        whole,
        "the copy deleted, nothing changes hands"
    );
    assert_eq!(emb.audio, 65);
    assert_eq!(counts(&conn).unwrap(), (1, 65));
}

#[test]
fn a_copy_takes_over_when_the_recording_it_waits_behind_changes() {
    let t = Tree::new("media-copy-changes");
    let Some(a) = tone(&t, "a.wav", 440, 20) else {
        return;
    };
    let b = t.root().join("b.wav");
    fs::copy(&a, &b).unwrap();
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &types);
    let first = PathBuf::from(&partial(&conn, 10).unwrap()[0].0);
    let second = if first == a { b } else { a };
    let another_recording_under_the_same_name = first.file_name().unwrap().to_str().unwrap();
    tone(&t, another_recording_under_the_same_name, 880, 30).unwrap();
    let st = check(&mut conn, &mut emb, &t, &types);
    assert_eq!((st.files_embedded, st.duplicates), (1, 0));
    let mut waiting = partial(&conn, 10).unwrap();
    waiting.sort();
    let mut want = [
        (first.to_str().unwrap().to_owned(), 0, 30),
        (second.to_str().unwrap().to_owned(), 0, 20),
    ];
    want.sort();
    assert_eq!(waiting, want);
}

const TWO_CHUNKS: [(usize, String); 2] = [(0, String::new()), (5, String::new())];

/// An index from before a file waiting in `partial` counted as holding its
/// content: the two triggers, and of three copies two each with a partial
/// row and chunks.
fn index_where_two_copies_both_waited(t: &Tree) {
    let conn = t.db();
    conn.execute_batch(
        "DROP TRIGGER hand_over;
         CREATE TRIGGER files_hand_over BEFORE DELETE ON files
         WHEN OLD.sha256 IS NOT NULL
         BEGIN
             UPDATE chunks
             SET file_id = (SELECT id FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id LIMIT 1)
             WHERE file_id = OLD.id
               AND EXISTS (SELECT 1 FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id);
         END;
         CREATE TRIGGER partial_hand_over BEFORE DELETE ON files
         WHEN OLD.sha256 IS NOT NULL
         BEGIN
             UPDATE partial
             SET file_id = (SELECT id FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id LIMIT 1)
             WHERE file_id = OLD.id
               AND EXISTS (SELECT 1 FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id);
         END;
         INSERT INTO files (id, path, mtime, size, sha256) VALUES
             (1, '/v/a.mp4', 1, 1, x'aa'), (2, '/v/b.mp4', 1, 1, x'aa'), (3, '/v/c.mp4', 1, 1, x'aa');
         INSERT INTO partial (file_id, done, total, media) VALUES (1, 300, 900, 1), (2, 300, 900, 1);",
    )
    .unwrap();
    for id in [1, 2] {
        insert_media_chunks(&conn, id);
    }
    let unique = conn
        .execute("DELETE FROM files WHERE id = 1", [])
        .unwrap_err();
    assert!(unique.to_string().contains("partial.file_id"), "{unique}");
}

fn insert_media_chunks(conn: &Connection, file_id: i64) {
    let vectors = vec![FakeEmbed::vector("sound"); 2];
    insert_chunks(conn, file_id, &TWO_CHUNKS, &vectors, &[Kind::Media; 2]).unwrap();
}

#[test]
fn an_index_where_two_copies_both_waited_is_put_right() {
    let t = Tree::new("media-two-rows");
    index_where_two_copies_both_waited(&t);
    let conn = t.db();
    let rows = |sql: &str| -> Vec<i64> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    assert_eq!(
        rows("SELECT file_id FROM chunks"),
        [1, 1],
        "the first keeps what it has, the second is a copy like the third"
    );
    assert_eq!(rows("SELECT file_id FROM partial"), [1]);
    assert_eq!(
        rows(
            "SELECT count(*) FROM sqlite_master WHERE type = 'trigger' AND name LIKE '%hand_over'"
        ),
        [1]
    );
    conn.execute("DELETE FROM files WHERE id = 1", []).unwrap();
    assert_eq!(
        rows("SELECT file_id FROM chunks"),
        [2, 2],
        "one copy takes the chunks and the row, once"
    );
    assert_eq!(rows("SELECT file_id FROM partial"), [2]);
    conn.execute("DELETE FROM files WHERE id = 3", []).unwrap();
    assert_eq!(rows("SELECT file_id FROM chunks"), [2, 2]);

    conn.execute_batch(
        "INSERT INTO files (id, path, mtime, size, sha256) VALUES (4, '/v/d.mp4', 1, 1, x'aa');
         INSERT INTO partial (file_id, done, total, media) VALUES (4, 0, 900, 1);",
    )
    .unwrap();
    insert_media_chunks(&conn, 4);
    conn.execute("DELETE FROM files WHERE id = 4", []).unwrap();
    assert_eq!(
        rows("SELECT file_id FROM chunks"),
        [2, 2],
        "two holding the content again, deleting one leaves the other's chunks once"
    );
    assert_eq!(rows("SELECT done FROM partial"), [300], "and its row");
}

/// A 12 s float WAV of a tone in which some samples are NaN.
fn broken_wav(t: &Tree, name: &str) -> PathBuf {
    let mut data = Vec::new();
    for i in 0..16_000 * 12 {
        let v = if i % 1000 == 7 {
            f32::NAN
        } else {
            0.3 * (i as f32 * 440.0 * std::f32::consts::TAU / 16_000.0).sin()
        };
        data.extend(v.to_le_bytes());
    }
    let mut wav = Vec::new();
    wav.extend(b"RIFF");
    wav.extend((36 + data.len() as u32).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    const FMT_BYTES: u32 = 16;
    const IEEE_FLOAT: u16 = 3;
    const MONO: u16 = 1;
    const RATE: u32 = 16_000;
    const SAMPLE_BYTES: u16 = 4;
    wav.extend(FMT_BYTES.to_le_bytes());
    wav.extend(IEEE_FLOAT.to_le_bytes());
    wav.extend(MONO.to_le_bytes());
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * u32::from(SAMPLE_BYTES)).to_le_bytes());
    wav.extend(SAMPLE_BYTES.to_le_bytes());
    wav.extend((SAMPLE_BYTES * 8).to_le_bytes());
    wav.extend(b"data");
    wav.extend((data.len() as u32).to_le_bytes());
    wav.extend(data);
    let path = t.root().join(name);
    fs::write(&path, wav).unwrap();
    path
}

#[test]
fn sound_that_isnt_numbers_stops_its_file_and_not_the_ones_after() {
    let t = Tree::new("media-nan");
    if !crate::extract::media::ffmpeg() {
        return;
    }
    let broken = broken_wav(&t, "broken.wav");
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &types);
    let fine = tone(&t, "fine.wav", 440, 12).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    assert_eq!(partial(&conn, 10).unwrap().len(), 2);

    let stopped = slice(&mut conn, &mut emb, &types).unwrap();
    assert!(
        matches!(stopped, Rest::Parts { ref path, done: 0, chunks: 0, .. } if path == broken.to_str().unwrap()),
        "{stopped:?}"
    );
    assert_eq!(emb.audio, 0);
    let next = slice(&mut conn, &mut emb, &types).unwrap();
    assert!(
        matches!(next, Rest::Parts { ref path, done: 12, chunks: 2, .. } if path == fine.to_str().unwrap()),
        "{next:?}"
    );
    assert!(slice(&mut conn, &mut emb, &types).is_none());
    assert_eq!(
        check(&mut conn, &mut emb, &t, &types).files_embedded,
        0,
        "not tried again until it changes"
    );
    assert!(!has_partial(&conn, true).unwrap());
}

#[test]
fn a_recording_the_model_fails_on_goes_behind_the_others() {
    let t = Tree::new("media-model-fails");
    let Some(a) = tone(&t, "a.wav", 440, 12) else {
        return;
    };
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    check(&mut conn, &mut emb, &t, &types);
    let b = tone(&t, "b.wav", 880, 12).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    let line = |conn: &Connection| -> Vec<String> {
        let waiting = partial(conn, 10).unwrap();
        waiting.into_iter().map(|w| w.0).collect()
    };
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    assert_eq!(line(&conn), [a, b]);

    emb.audio_fails = true;
    let failed = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    );
    assert!(format!("{:#}", failed.unwrap_err()).contains("degenerate"));
    assert_eq!(line(&conn), [b, a], "still waiting, but no longer first");
    emb.audio_fails = false;
    let next = slice(&mut conn, &mut emb, &types).unwrap();
    assert!(matches!(next, Rest::Parts { ref path, done: 12, .. } if path == b));
    let last = slice(&mut conn, &mut emb, &types).unwrap();
    assert!(matches!(last, Rest::Parts { ref path, done: 12, .. } if path == a));
    assert!(!has_partial(&conn, true).unwrap());

    let c = tone(&t, "c.wav", 660, 12).unwrap();
    let d = tone(&t, "d.wav", 990, 12).unwrap();
    check(&mut conn, &mut emb, &t, &types);
    let before = line(&conn);
    assert_eq!(before.len(), 2, "{c:?} {d:?}");
    assert!(
        index_rest(
            &mut conn,
            &mut emb,
            &types,
            &mut ReadAhead::default(),
            &mut |_, _| bail!("stop")
        )
        .is_err()
    );
    assert_eq!(
        line(&conn),
        before,
        "a stop is not the model failing: the file keeps its place"
    );
}

#[test]
fn media_waits_while_its_models_are_not_fetched() {
    let t = Tree::new("media-no-models");
    let Some(_) = tone(&t, "a.wav", 440, 12) else {
        return;
    };
    let line = format!("{}\n", "lorem ipsum dolor sit amet ".repeat(3));
    let book = t.write("book.txt", &line.repeat(1500));
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed {
        no_media_models: true,
        ..FakeEmbed::default()
    };
    check(&mut conn, &mut emb, &t, &types);
    while let Some(rest) = slice(&mut conn, &mut emb, &types) {
        assert!(matches!(rest, Rest::Parts { ref path, .. } if path == book.to_str().unwrap()));
    }
    assert!(!has_partial(&conn, false).unwrap());
    assert!(has_partial(&conn, true).unwrap());
    assert_eq!(emb.audio, 0, "the recording is neither decoded nor failed");
    emb.no_media_models = false;
    assert!(slice(&mut conn, &mut emb, &types).is_some());
    assert_eq!(emb.audio, 2);
}

/// Subtitles only, behind a partial row: a film replaced under the same
/// stamp since it was recorded.
#[test]
fn a_file_found_with_neither_track_stops_instead_of_panicking() {
    let t = Tree::new("media-subtitles");
    if !crate::extract::media::ffmpeg() {
        return;
    }
    let srt = t.0.join("lines.srt");
    fs::write(
        &srt,
        "1\n00:00:01,000 --> 00:00:04,000\nhello\n\n2\n00:00:20,000 --> 00:00:24,000\nbye\n",
    )
    .unwrap();
    let path = t.root().join("subtitles.mkv");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(&srt)
        .args(["-c:s", "srt"])
        .arg(&path)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let types = media_on(None);
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let st = check(&mut conn, &mut emb, &t, &types);
    assert_eq!(st.files_embedded, 0);
    assert!(!has_partial(&conn, true).unwrap());
    conn.execute(
        "INSERT INTO partial (file_id, done, total, media)
         SELECT id, 0, 24, 1 FROM files WHERE path = ?1",
        [path.to_str().unwrap()],
    )
    .unwrap();
    let stopped = slice(&mut conn, &mut emb, &types).unwrap();
    assert!(
        matches!(
            stopped,
            Rest::Parts {
                done: 0,
                chunks: 0,
                ..
            }
        ),
        "{stopped:?}"
    );
    assert!(!has_partial(&conn, true).unwrap());
}

#[test]
fn the_longest_media_indexed_follows_the_setting() {
    let t = Tree::new("media-length");
    let Some(path) = tone(&t, "talk.wav", 440, 40) else {
        return;
    };
    let key = path.to_str().unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let hashed = |conn: &Connection| -> bool {
        conn.query_row(
            "SELECT sha256 IS NOT NULL FROM files WHERE path = ?1",
            [key],
            |r| r.get(0),
        )
        .unwrap()
    };

    let short = media_on(Some(30.0));
    let st = check(&mut conn, &mut emb, &t, &short);
    assert_eq!((st.files_seen, st.files_embedded), (1, 0));
    assert!(
        !hashed(&conn),
        "over the longest, not so much as read for its hash"
    );
    assert!(!has_partial(&conn, true).unwrap());
    assert_eq!(check(&mut conn, &mut emb, &t, &short).files_embedded, 0);
    purge_types(&conn, &media_on(Some(35.0))).unwrap();
    assert!(
        !has_partial(&conn, true).unwrap(),
        "left alone while the limit moves but not past it"
    );

    let long = media_on(Some(60.0));
    assert_eq!(purge_types(&conn, &long).unwrap(), 0);
    assert!(
        has_partial(&conn, true).unwrap(),
        "raised past it, taken up without waiting for the file to change"
    );
    let again = slice(&mut conn, &mut emb, &long).unwrap();
    assert!(matches!(again, Rest::Again(_)), "{again:?}");
    assert!(hashed(&conn));
    let whole = slice(&mut conn, &mut emb, &long).unwrap();
    assert!(matches!(whole, Rest::Parts { done: 40, .. }), "{whole:?}");
    assert_eq!(media_chunks(&conn, &path).len(), 7);

    purge_types(&conn, &short).unwrap();
    assert!(media_chunks(&conn, &path).is_empty());
    assert!(is_indexed(&conn, key).unwrap());
    let st = check(&mut conn, &mut emb, &t, &short);
    assert_eq!(
        (st.files_seen, st.files_embedded),
        (1, 0),
        "lowered under it, a check finds nothing to do"
    );
    assert!(!has_partial(&conn, true).unwrap());

    let heard = emb.audio;
    purge_types(&conn, &long).unwrap();
    let whole = slice(&mut conn, &mut emb, &long).unwrap();
    assert!(matches!(whole, Rest::Parts { done: 40, .. }), "{whole:?}");
    assert_eq!(media_chunks(&conn, &path).len(), 7);
    assert_eq!(emb.audio, heard + 7, "raised again, queued as it is");

    let copy = t.root().join("copy.wav");
    fs::copy(&path, &copy).unwrap();
    assert_eq!(check(&mut conn, &mut emb, &t, &long).duplicates, 1);
    purge_types(&conn, &short).unwrap();
    purge_types(&conn, &long).unwrap();
    assert_eq!(
        partial(&conn, 10).unwrap().len(),
        1,
        "a copy of one that fits is its copy, not a second run"
    );

    // Turning the duration limit off takes up previously skipped files too.
    purge_types(&conn, &short).unwrap();
    assert!(!has_partial(&conn, true).unwrap());
    let unlimited = media_on(None);
    purge_types(&conn, &unlimited).unwrap();
    assert_eq!(
        partial(&conn, 10).unwrap().len(),
        1,
        "with the limit turned off, skipped media is queued for indexing"
    );
}

fn one(conn: &mut Connection, emb: &mut FakeEmbed, path: &Path, types: &FileTypes) -> Outcome {
    index_file(conn, emb, path, types, &mut |_, _| Ok(())).unwrap()
}

fn images_on() -> FileTypes {
    let mut formats = crate::config::Formats::default();
    formats.images.enabled = Some(true);
    FileTypes::new(&formats).unwrap()
}

fn stored_hash(conn: &Connection, path: &Path) -> Option<Vec<u8>> {
    conn.query_row(
        "SELECT sha256 FROM files WHERE path = ?1",
        [path.to_str().unwrap()],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn a_path_that_is_not_text_is_skipped_without_a_row() {
    use std::os::unix::ffi::OsStrExt;
    let t = Tree::new("odd-path");
    let path = t.root().join(std::ffi::OsStr::from_bytes(b"odd\xff.md"));
    fs::write(&path, "readable words\n").unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let out = one(&mut conn, &mut emb, &path, &FileTypes::default());
    assert!(matches!(out, Outcome::Skipped));
    assert_eq!((emb.documents, counts(&conn).unwrap()), (0, (0, 0)));
}

#[test]
fn a_text_file_that_stops_being_valid_text_leaves_the_index() {
    let t = Tree::new("bad-bytes");
    let path = t.write("a.md", "plain words\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = FileTypes::default();
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Embedded(1)
    ));
    fs::write(&path, b"broken \xff\xfe bytes, and longer than before").unwrap();
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Skipped
    ));
    assert_eq!(counts(&conn).unwrap(), (0, 0));
}

#[test]
fn a_file_indexed_before_hashes_gets_its_hash_and_is_not_embedded_again() {
    let t = Tree::new("legacy-hash");
    let path = t.write("a.md", "an older index\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = FileTypes::default();
    one(&mut conn, &mut emb, &path, &types);
    let hash = stored_hash(&conn, &path).unwrap();
    conn.execute("UPDATE files SET sha256 = NULL", []).unwrap();

    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unchanged
    ));
    assert_eq!(stored_hash(&conn, &path), Some(hash));
    assert_eq!((emb.documents, counts(&conn).unwrap()), (1, (1, 1)));
}

#[test]
fn a_file_indexed_before_hashes_gives_up_its_chunks_to_an_older_copy() {
    let t = Tree::new("legacy-copy");
    let first = t.write("a.md", "the same words\n");
    let copy = t.write("b.md", "the same words\n");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = FileTypes::default();
    one(&mut conn, &mut emb, &first, &types);
    assert!(matches!(
        one(&mut conn, &mut emb, &copy, &types),
        Outcome::Duplicate
    ));
    as_before_hashes(&conn, &copy, &first);
    assert_eq!(counts(&conn).unwrap(), (2, 2));

    assert!(matches!(
        one(&mut conn, &mut emb, &copy, &types),
        Outcome::Duplicate
    ));
    assert_eq!(counts(&conn).unwrap(), (2, 1));
    assert!(stored_hash(&conn, &copy).is_some());
    assert_eq!(emb.documents, 1);
}

/// `copy` as an index from before hashes had it: no hash, and chunks of its
/// own, the same as `first`'s.
fn as_before_hashes(conn: &Connection, copy: &Path, first: &Path) {
    conn.execute(
        "UPDATE files SET sha256 = NULL WHERE path = ?1",
        [copy.to_str()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO chunks (file_id, start_line, text, embedding, kind)
         SELECT (SELECT id FROM files WHERE path = ?1), start_line, text, embedding, kind
         FROM chunks WHERE file_id = (SELECT id FROM files WHERE path = ?2)",
        [copy.to_str(), first.to_str()],
    )
    .unwrap();
}

#[test]
fn generated_code_is_kept_as_a_row_with_no_chunks_and_not_read_again() {
    let t = Tree::new("generated-code");
    let path = t.write(
        "gen.rs",
        "// Code generated by a tool. DO NOT EDIT.\nfn main() {}\n",
    );
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = code_on();
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unreadable { no_decoder: false }
    ));
    assert_eq!((emb.documents, counts(&conn).unwrap()), (0, (1, 0)));
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unchanged
    ));
}

#[test]
fn an_image_that_does_not_decode_is_kept_as_a_row_with_no_chunks() {
    let t = Tree::new("bad-image");
    let path = t.write("broken.png", "this is not a png");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = images_on();
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unreadable { no_decoder: false }
    ));
    assert_eq!((emb.images, counts(&conn).unwrap()), (0, (1, 0)));
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unchanged
    ));
}

#[test]
fn unreadable_marked_image_with_copy_clears_reindex_and_keeps_chunks() {
    let t = Tree::new("bad-marked-copy");
    let bytes = b"not a valid png image payload";
    let a = t.write("a.png", std::str::from_utf8(bytes).unwrap());
    let b = t.write("b.png", std::str::from_utf8(bytes).unwrap());
    let a_key = a.to_str().unwrap().to_owned();
    let b_key = b.to_str().unwrap().to_owned();
    let meta_a = fs::metadata(&a).unwrap();
    let meta_b = fs::metadata(&b).unwrap();
    let mtime_a = meta_a
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let mtime_b = meta_b
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let hash = Sha256::digest(bytes).to_vec();

    let mut conn = t.db();
    conn.execute(
        "INSERT INTO files (path, mtime, size, sha256, reindex) VALUES (?1, ?2, ?3, ?4, 1)",
        params![&a_key, mtime_a, meta_a.len() as i64, &hash],
    )
    .unwrap();
    let a_id = conn.last_insert_rowid();
    insert_chunks(
        &conn,
        a_id,
        &[(0, String::new())],
        &[FakeEmbed::vector("old picture")],
        &[Kind::Image],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO files (path, mtime, size, sha256, reindex) VALUES (?1, ?2, ?3, ?4, 0)",
        params![&b_key, mtime_b, meta_b.len() as i64, &hash],
    )
    .unwrap();

    let mut emb = FakeEmbed::default();
    let types = images_on();
    assert!(matches!(
        one(&mut conn, &mut emb, &a, &types),
        Outcome::Unreadable { no_decoder: false }
    ));

    let (a_reindex, a_chunks): (i64, i64) = conn
        .query_row(
            "SELECT f.reindex, (SELECT count(*) FROM chunks c WHERE c.file_id = f.id)
             FROM files f WHERE f.path = ?1",
            [&a_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let (b_reindex, b_chunks): (i64, i64) = conn
        .query_row(
            "SELECT f.reindex, (SELECT count(*) FROM chunks c WHERE c.file_id = f.id)
             FROM files f WHERE f.path = ?1",
            [&b_key],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(a_reindex, 0, "holder reindex mark must be cleared");
    assert_eq!(a_chunks, 1, "holder keeps its existing searchable chunk");
    assert_eq!(b_reindex, 0, "copy must not inherit reindex mark");
    assert_eq!(b_chunks, 0, "copy must not receive chunks from hand_over");

    let stale = stale_with_mtime(&conn, &t.root(), &Excludes::default(), &types).unwrap();
    assert!(
        stale.is_empty(),
        "neither copy should remain queued: {stale:?}"
    );
}

#[test]
fn concurrent_open_upgrades_hand_over_trigger_without_race() {
    let dir = std::env::temp_dir().join(format!("vinosearch-handover-race-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    for iter in 0..60 {
        let db_path = dir.join(format!("i-{iter}.sqlite"));
        {
            let conn = schema::open(&db_path).unwrap();
            conn.execute_batch(
                "DROP TRIGGER IF EXISTS hand_over;
                 CREATE TRIGGER hand_over BEFORE DELETE ON files
                 WHEN OLD.sha256 IS NOT NULL
                   AND NOT EXISTS (
                       SELECT 1 FROM files f WHERE f.sha256 = OLD.sha256 AND f.id != OLD.id
                         AND (EXISTS (SELECT 1 FROM chunks c WHERE c.file_id = f.id)
                              OR EXISTS (SELECT 1 FROM partial p WHERE p.file_id = f.id)))
                 BEGIN
                     UPDATE chunks
                     SET file_id = (SELECT min(id) FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id)
                     WHERE file_id = OLD.id
                       AND EXISTS (SELECT 1 FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id);
                     UPDATE partial
                     SET file_id = (SELECT min(id) FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id)
                     WHERE file_id = OLD.id
                       AND EXISTS (SELECT 1 FROM files WHERE sha256 = OLD.sha256 AND id != OLD.id);
                 END;",
            )
            .unwrap();
        }

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let p = db_path.clone();
                let b = barrier.clone();
                std::thread::spawn(move || {
                    b.wait();
                    schema::open(&p).map(|_| ())
                })
            })
            .collect();
        for h in handles {
            h.join()
                .expect("thread panicked")
                .unwrap_or_else(|e| panic!("iter {iter} open failed: {e:#}"));
        }

        let conn = schema::open(&db_path).unwrap();
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'hand_over'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            sql.contains("reindex"),
            "iter {iter}: upgraded trigger must include reindex: {sql}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_image_is_one_chunk_of_its_own_with_no_text() {
    let t = Tree::new("good-image");
    let path = t.root().join("dot.png");
    image::RgbImage::from_pixel(32, 32, image::Rgb([200, 30, 30]))
        .save(&path)
        .unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = images_on();
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Embedded(1)
    ));
    assert_eq!((emb.images, emb.documents), (1, 0));
    let (kind, line, text): (i64, i64, String) = conn
        .query_row("SELECT kind, start_line, text FROM chunks", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!((kind, line, text.as_str()), (Kind::Image as i64, 0, ""));
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unchanged
    ));
}

#[test]
fn an_indexed_photo_and_its_copy_are_found_by_the_camera() {
    use crate::extract::photo::tests::{exif, jpeg};
    let t = Tree::new("photo-camera");
    let photo = jpeg(64, 48, &exif("Apple", "iPhone 15", "2024:06:15 14:03:22"));
    fs::write(t.root().join("a.jpg"), &photo).unwrap();
    fs::write(t.root().join("copy.jpg"), &photo).unwrap();
    fs::write(t.root().join("other.jpg"), jpeg(64, 48, &[])).unwrap();
    let mut conn = t.db();
    check(&mut conn, &mut FakeEmbed::default(), &t, &images_on());
    for q in ["photos taken with my iphone", "photos taken in june 2024"] {
        let query = Query::parse_for(&conn, q).unwrap();
        assert!(query.lists_files(), "{q}");
        let hits = list(&conn, &query.filter, 10).unwrap();
        assert_eq!(hits.len(), 1, "{q}");
        assert_eq!(hits[0].copies.len(), 1, "{q}");
    }
}

#[test]
fn a_session_that_does_not_parse_keeps_a_row_and_is_not_parsed_again() {
    let t = Tree::new("session-garbage");
    let path = t.write("junk.vwsession", "not a zip at all");
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = sessions_on();
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Embedded(0)
    ));
    assert_eq!((emb.documents, counts(&conn).unwrap()), (0, (1, 0)));
    assert!(matches!(
        one(&mut conn, &mut emb, &path, &types),
        Outcome::Unchanged
    ));
}

/// A wholly scanned PDF is written with no chunks at once, and its pages are
/// OCR'd one an `index_rest` call (#275). Skips without poppler.
#[test]
fn a_scanned_pdf_is_read_a_page_a_call_from_index_rest() {
    if !crate::ml::ocr::poppler() {
        eprintln!("skipped: no pdftoppm");
        return;
    }
    let t = Tree::new("scan-lane");
    let scan = t.root().join("scan.pdf");
    fs::write(&scan, crate::extract::tests::scanned_pdf(3)).unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed {
        reads: Some("invoice for the boiler repair".to_owned()),
        ..Default::default()
    };
    let types = documents_on();
    let st = run_with(&mut conn, &mut emb, &t.root(), &types);
    assert_eq!((st.chunks, emb.ocr_reads), (0, 0), "nothing read inline");
    let key = scan.to_str().unwrap().to_owned();
    assert_eq!(partial(&conn, 10).unwrap(), [(key.clone(), 0, 3)]);

    let first = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    .unwrap();
    assert!(
        matches!(
            first,
            Rest::Parts {
                done: 1,
                total: 3,
                chunks: 1,
                ..
            }
        ),
        "{first:?}"
    );
    assert_eq!(emb.ocr_reads, 1, "one page a call");
    while index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    .is_some()
    {}
    assert_eq!(emb.ocr_reads, 3);
    assert!(partial(&conn, 10).unwrap().is_empty());
    assert_eq!(counts(&conn).unwrap(), (1, 3));
}

/// Scans wait for the rest of long documents, and the newest scan goes first.
#[test]
fn scans_come_after_long_documents_newest_first() {
    if !crate::ml::ocr::poppler() {
        eprintln!("skipped: no pdftoppm");
        return;
    }
    let t = Tree::new("scan-order");
    let line = format!("{}\n", "lorem ipsum dolor sit amet ".repeat(3));
    let book = t.write("book.txt", &line.repeat(1500));
    let (old, new) = (t.root().join("old.pdf"), t.root().join("new.pdf"));
    fs::write(&old, crate::extract::tests::scanned_pdf(2)).unwrap();
    fs::write(&new, crate::extract::tests::scanned_pdf(1)).unwrap();
    let last_year = SystemTime::now() - Duration::from_secs(365 * 24 * 3600);
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(last_year)
        .unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed {
        reads: Some("a page of an old letter".to_owned()),
        ..Default::default()
    };
    let types = documents_on();
    run_with(&mut conn, &mut emb, &t.root(), &types);
    let mut order: Vec<String> = Vec::new();
    while let Some(rest) = index_rest(
        &mut conn,
        &mut emb,
        &types,
        &mut ReadAhead::default(),
        &mut |_, _| Ok(()),
    )
    .unwrap()
    {
        let Rest::Parts { path, .. } = rest else {
            panic!("nothing changed: {rest:?}")
        };
        if order.last() != Some(&path) {
            order.push(path);
        }
    }
    let key = |p: &Path| p.to_str().unwrap().to_owned();
    assert_eq!(order, [key(&book), key(&new), key(&old)]);
}

fn documents_on() -> FileTypes {
    let mut formats = crate::config::Formats::default();
    formats.documents.enabled = Some(true);
    FileTypes::new(&formats).unwrap()
}

fn run_with(conn: &mut Connection, emb: &mut FakeEmbed, root: &Path, types: &FileTypes) -> Stats {
    index(
        conn,
        emb,
        root,
        &Excludes::default(),
        types,
        &mut |_, _, _| Ok(()),
    )
    .unwrap()
}

#[test]
fn a_file_marked_by_rechunk_is_searchable_until_its_new_chunks_replace_the_old() {
    let t = Tree::new("rechunk");
    let long = t.write("long.md", &"1,2;".repeat(400));
    t.write("copy.md", &"1,2;".repeat(400));
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    run(&mut conn, &mut emb, &t.root());
    let chunks = |c: &Connection| -> i64 {
        c.query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
            .unwrap()
    };
    let whole = chunks(&conn);
    conn.execute("DELETE FROM chunks WHERE id > 1", []).unwrap();
    conn.execute("UPDATE chunks SET text = ?1", ["1,2;".repeat(200)])
        .unwrap();

    assert_eq!(rechunk(&conn).unwrap(), 2);
    assert_eq!(chunks(&conn), 1);
    let behind = stale(
        &conn,
        &t.root(),
        &Excludes::default(),
        &FileTypes::default(),
    )
    .unwrap();
    assert!(behind.contains(&long));

    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!((st.files_embedded, st.duplicates), (1, 1));
    assert_eq!(chunks(&conn), whole);
}

fn stored(conn: &Connection) -> Vec<(String, Vec<u8>)> {
    conn.prepare("SELECT text, embedding FROM chunks ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn an_edit_embeds_only_the_chunks_it_changed() {
    let t = Tree::new("edit");
    let lines: Vec<String> = (0..60)
        .map(|i| format!("line {i} says something about topic {}", i * 7))
        .collect();
    let path = t.write("long.md", &lines.join("\n"));
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    run(&mut conn, &mut emb, &t.root());
    let all = emb.documents;
    assert!(all > 2);

    let edited = lines.join("\n") + "\na last line added since";
    fs::write(&path, &edited).unwrap();
    let st = run(&mut conn, &mut emb, &t.root());
    assert_eq!((st.files_embedded, emb.documents), (1, all + 1));

    let fresh = Tree::new("edit-fresh");
    fresh.write("long.md", &edited);
    let mut other = fresh.db();
    run(&mut other, &mut FakeEmbed::default(), &fresh.root());
    assert_eq!(stored(&conn), stored(&other));
}

#[test]
fn an_edited_document_embeds_only_the_chunks_it_changed() {
    use crate::extract::session::tests::{SUMMARY_TEXT, bundle};
    let t = Tree::new("edit-session");
    let path = t.root().join("2026-10-27-140512.vwsession");
    fs::write(&path, bundle(None, SESSION_V1)).unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    let types = sessions_on();
    one(&mut conn, &mut emb, &path, &types);
    let transcript = emb.documents;

    fs::write(&path, bundle(Some(SUMMARY_TEXT), SESSION_V1)).unwrap();
    one(&mut conn, &mut emb, &path, &types);
    assert_eq!(emb.documents, transcript + 1);
    assert_eq!(session_parts(&conn, &path), (1, 1));
}

#[test]
fn a_pictures_vector_is_not_taken_for_its_text() {
    let t = Tree::new("edit-picture");
    let conn = t.db();
    super::tests::file_with(&conn, "/a.png", &[(Kind::Image, 0), (Kind::Document, 1)]);
    conn.execute(
        "UPDATE chunks SET embedding = zeroblob(?1)",
        [DIM as i64 * 4],
    )
    .unwrap();
    conn.execute(
        "UPDATE chunks SET text = 'words' WHERE kind = ?1",
        [Kind::Document as i64],
    )
    .unwrap();
    let old = OldVectors::of(&conn, "/a.png").unwrap();
    assert_eq!(old.0.keys().collect::<Vec<_>>(), ["words"]);
}

#[test]
fn a_filtered_query_finds_only_the_indexed_files_it_describes() {
    let t = Tree::new("filters");
    let old = t.write("old.md", "the lease for the flat\n");
    let new = t.write("new.md", "the lease for the flat, signed again\n");
    let two_years_ago = SystemTime::now() - Duration::from_secs(2 * 365 * 24 * 3600);
    fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(two_years_ago)
        .unwrap();
    let mut conn = t.db();
    let mut emb = FakeEmbed::default();
    run(&mut conn, &mut emb, &t.root());
    let vectors = Vectors::load(&conn).unwrap();
    let mut found = |query: &str| -> Vec<String> {
        crate::service::worker::matches(&conn, &mut emb, &vectors, query, 10)
            .unwrap()
            .into_iter()
            .map(|h| h.path)
            .collect()
    };
    let (old, new) = (old.to_str().unwrap(), new.to_str().unwrap());
    assert_eq!(found("the lease").len(), 2);
    assert_eq!(found("lease from last week"), [new]);
    assert_eq!(found("lease older than a year"), [old]);
    assert_eq!(found("documents under 1 mb"), [new, old]);
    assert!(found("pdfs about the lease").is_empty());
}

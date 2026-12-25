mod cli;
mod eval;
mod extract;
mod index;
mod ml;
mod proc;
mod search;
mod service;

use cli::service::KrunnerMode;
use ml::{embed, model, runtime};
use search::menu;
use service::{install, krunner, worker};

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;
use vinosearch_shared::config;

/// Search local files by content.
#[derive(Parser)]
#[command(version = vinosearch_shared::version::VERSION)]
struct Cli {
    /// OpenVINO runtime directory [default: ~/.local/lib/vinosearch/openvino]
    #[arg(long, global = true, env = "VINOSEARCH_OPENVINO_DIR")]
    openvino_dir: Option<PathBuf>,
    /// Settings file [default: ~/.config/vinosearch/config.toml]
    #[arg(long, global = true, env = "VINOSEARCH_CONFIG")]
    config: Option<PathBuf>,
    /// Inference device (auto, NPU, GPU, or CPU) [default: config, or auto]
    #[arg(long, global = true)]
    device: Option<String>,
    /// Unload the model after idle minutes; 0 keeps it loaded [default: config, else 5]
    #[arg(long, global = true, env = "VINOSEARCH_IDLE_UNLOAD_MINUTES")]
    idle_unload_minutes: Option<f64>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check the NPU, driver, and OpenVINO runtime.
    Doctor {
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
    /// Download required models (verified against pinned SHA-256).
    FetchModel,
    /// Delete downloaded models (keeps the index).
    DeleteModel,
    /// Index files under each path (skips unchanged files).
    Index {
        paths: Vec<PathBuf>,
        /// Skip confirmation prompt.
        #[arg(short, long)]
        yes: bool,
    },
    /// Estimate indexing time and size for each path.
    Estimate {
        paths: Vec<PathBuf>,
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run or manage the background search service.
    Krunner {
        /// Install the service, autostart, and desktop search integration.
        #[arg(long)]
        install: bool,
        /// Stop and remove the service and desktop search integrations.
        #[arg(long, conflicts_with = "install")]
        uninstall: bool,
        /// Run the service worker directly (internal).
        #[arg(long, hide = true, conflicts_with_all = ["install", "uninstall"])]
        worker: bool,
    },
    /// Enable or disable a desktop search integration (kde, gnome, or menu).
    Integrate {
        place: install::Place,
        /// Disable this integration (keeps the service).
        #[arg(long)]
        off: bool,
    },
    /// Watch indexed folders and re-index changes in the foreground.
    Watch,
    /// Search through a dmenu-style launcher (fuzzel, wofi, rofi, tofi, or bemenu).
    Menu {
        /// Custom dmenu-style launcher command [default: auto-detected]
        #[arg(long, env = "VINOSEARCH_LAUNCHER")]
        launcher: Option<String>,
    },
    /// Search the index.
    Search {
        query: String,
        /// Number of results.
        #[arg(short, default_value_t = 10)]
        n: usize,
    },
    /// Find indexed images visually similar to IMAGE.
    Similar {
        image: PathBuf,
        /// Number of results.
        #[arg(short, default_value_t = 10)]
        n: usize,
        /// Minimum similarity score (-1 to 1) [default: none]
        #[arg(long)]
        min_score: Option<f32>,
    },
    /// Evaluate search quality against a testbed directory.
    Eval {
        testbed: PathBuf,
        /// Queries and thresholds file.
        #[arg(long, default_value = "evals/queries.toml")]
        queries: PathBuf,
        /// Include image queries (requires vision encoder).
        #[arg(long)]
        images: bool,
        /// Output JSON.
        #[arg(long)]
        json: bool,
        /// Encrypt the temporary index in memory.
        #[arg(long)]
        encrypted: bool,
        /// Minimum recall@1 threshold [default: from queries file]
        #[arg(long)]
        min_recall_at_1: Option<f64>,
        /// Minimum recall@5 threshold [default: from queries file]
        #[arg(long)]
        min_recall_at_5: Option<f64>,
        /// Minimum MRR threshold [default: from queries file]
        #[arg(long)]
        min_mrr: Option<f64>,
    },
    /// Print OCR text extracted from an image or PDF.
    ReadText { path: PathBuf },
    /// Extract document chunks as JSON (internal).
    #[command(hide = true)]
    Extract {
        path: PathBuf,
        #[arg(long, default_value_t = 0)]
        from: usize,
        #[arg(long, default_value_t = usize::MAX)]
        count: usize,
    },
    /// Write Flatpak export files under SHARE (internal).
    #[command(hide = true)]
    FlatpakExports {
        share: PathBuf,
        #[arg(long)]
        app_id: String,
    },
    /// Install a Flatpak release update (internal).
    #[command(hide = true)]
    FlatpakUpdate { tag: Option<String> },
}

pub(crate) fn cache_dir() -> Result<PathBuf> {
    Ok(vinosearch_shared::xdg::cache_home()?.join("vinosearch/ov-cache"))
}

pub(crate) fn embedder(openvino_dir: Option<PathBuf>, device: &str) -> Result<embed::Embedder> {
    let prefix = runtime::default_prefix(openvino_dir)?;
    runtime::load(&prefix)?;
    let dir = model::default_dir()?;
    if !model::present(&dir) {
        bail!(
            "model not found in {}; run: vinosearch fetch-model",
            dir.display()
        );
    }
    let cache = cache_dir()?;
    let t0 = Instant::now();
    let emb = embed::Embedder::new(
        openvino::Core::new()?,
        &dir,
        &model::vision_dir()?,
        &model::ocr_dir()?,
        device,
        &cache,
    )?;
    eprintln!(
        "model ready on {device} in {:.1} s",
        t0.elapsed().as_secs_f64()
    );
    Ok(emb)
}

struct Settings {
    path: PathBuf,
    file: config::Config,
    device: String,
    default_device: String,
    idle_unload_minutes: f64,
    excludes: config::Excludes,
    types: index::FileTypes,
    pinned: worker::Pinned,
}

fn settings(cli: &Cli) -> Result<Settings> {
    let path = match &cli.config {
        Some(p) => p.clone(),
        None => config::default_path()?,
    };
    let file = config::Config::load(&path)?;
    let idle_unload_minutes = cli
        .idle_unload_minutes
        .or(file.idle_unload_minutes)
        .unwrap_or(config::DEFAULT_IDLE_UNLOAD_MINUTES);
    config::idle_unload(idle_unload_minutes)?;
    let cli_explicit = cli.device.is_some();
    let cli_device = config::normalize_device(cli.device.as_deref());
    let file_device = config::normalize_device(file.device.as_deref());
    let default_device = if loads_model(&cli.command) && cli_device.is_none() {
        runtime::best_device(&runtime::default_prefix(cli.openvino_dir.clone())?)
    } else {
        config::DEFAULT_DEVICE.into()
    };
    let device = if cli_explicit {
        cli_device.unwrap_or_else(|| default_device.clone())
    } else {
        file_device.unwrap_or_else(|| default_device.clone())
    };
    Ok(Settings {
        device,
        default_device,
        idle_unload_minutes,
        excludes: file.excludes()?,
        types: index::FileTypes::new(&file.formats)?,
        pinned: worker::Pinned {
            device: cli_explicit,
            idle_unload: cli.idle_unload_minutes.is_some(),
        },
        file,
        path,
    })
}

/// Whether `command` runs a model, so needs a device. The device isn't
/// looked for otherwise: finding it starts OpenVINO.
fn loads_model(command: &Command) -> bool {
    match command {
        Command::Doctor { .. }
        | Command::Index { .. }
        | Command::Estimate { .. }
        | Command::Watch
        | Command::Search { .. }
        | Command::Similar { .. }
        | Command::Eval { .. }
        | Command::ReadText { .. } => true,
        Command::Krunner { worker, .. } => *worker,
        Command::FetchModel
        | Command::DeleteModel
        | Command::Integrate { .. }
        | Command::Menu { .. }
        | Command::Extract { .. }
        | Command::FlatpakExports { .. }
        | Command::FlatpakUpdate { .. } => false,
    }
}

fn worker_options(openvino_dir: Option<PathBuf>, s: Settings) -> Result<worker::Options> {
    Ok(worker::Options {
        openvino_dir,
        status: std::sync::Arc::new(worker::Status::new(&s.device)),
        device: s.device,
        default_device: s.default_device,
        idle: config::idle_unload(s.idle_unload_minutes).expect("checked in settings()"),
        excludes: s.excludes,
        types: s.types,
        config: s.path,
        file: s.file,
        pinned: s.pinned,
        db: index::default_db()?,
    })
}

pub(crate) fn snippet(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(140) {
        Some((i, _)) => format!("{}...", &flat[..i]),
        None => flat,
    }
}

/// Commands that must work whatever the config file says, so they run
/// before it is read: every document's parser child, and the update that
/// is how a broken release gets fixed.
fn run_without_settings(command: &Command) -> Option<Result<bool>> {
    match command {
        Command::Extract { path, from, count } => {
            Some(extract::child_main(path, *from, *count).map(|()| true))
        }
        Command::FlatpakExports { share, app_id } => {
            Some(service::flatpak::export(share, app_id).map(|()| true))
        }
        Command::FlatpakUpdate { tag } => Some(service::flatpak_update::run(tag.clone())),
        _ => None,
    }
}

fn run(cli: Cli) -> Result<bool> {
    if let Some(done) = run_without_settings(&cli.command) {
        return done;
    }
    let s = settings(&cli)?;
    let Cli {
        openvino_dir,
        device,
        idle_unload_minutes,
        command,
        ..
    } = cli;
    match command {
        Command::Doctor { json } => cli::models::doctor(openvino_dir, &s, json),
        Command::FetchModel => cli::models::fetch(&s),
        Command::DeleteModel => cli::models::delete(),
        Command::Index { paths, yes } => cli::index::index(&paths, yes, openvino_dir, &s),
        Command::Estimate { paths, json } => cli::index::estimate(&paths, json, &s),
        Command::Krunner {
            install,
            uninstall,
            worker,
        } => match KrunnerMode::of(install, uninstall, worker) {
            KrunnerMode::Install => {
                install::install(
                    openvino_dir.as_deref(),
                    device.as_deref(),
                    idle_unload_minutes,
                )?;
                Ok(true)
            }
            KrunnerMode::Uninstall => {
                install::uninstall()?;
                Ok(true)
            }
            KrunnerMode::Worker => cli::service::serve_and_exit(worker_options(openvino_dir, s)?),
            KrunnerMode::Supervise => krunner::supervise(),
        },
        Command::Integrate { place, off } => {
            install::integrate(place, !off)?;
            Ok(true)
        }
        Command::Menu { launcher } => {
            menu::run(
                launcher.as_deref(),
                s.file.editor.as_deref(),
                s.file.player.as_deref(),
            )?;
            Ok(true)
        }
        Command::Watch => cli::service::watch(worker_options(openvino_dir, s)?),
        Command::Search { query, n } => cli::search::search(&query, n, openvino_dir, &s),
        Command::Eval {
            testbed,
            queries,
            images,
            json,
            encrypted,
            min_recall_at_1,
            min_recall_at_5,
            min_mrr,
        } => {
            let q = eval::Queries::load(&queries)?;
            if images && !model::vision_present(&model::default_dir()?, &model::vision_dir()?) {
                bail!("--images needs the vision encoder; run fetch-model with images on");
            }
            let t = q.thresholds;
            let opts = eval::Options {
                testbed,
                images,
                json,
                encrypted,
                thresholds: eval::Thresholds {
                    recall_at_1: min_recall_at_1.unwrap_or(t.recall_at_1),
                    recall_at_5: min_recall_at_5.unwrap_or(t.recall_at_5),
                    mrr: min_mrr.unwrap_or(t.mrr),
                },
            };
            let emb = embedder(openvino_dir, &s.device)?;
            eval::run(&opts, &q, &s.device, emb)
        }
        Command::ReadText { path } => cli::models::read_text(&path, openvino_dir, &s),
        Command::Similar {
            image,
            n,
            min_score,
        } => cli::search::similar(image, n, min_score, openvino_dir, &s),
        Command::Extract { .. }
        | Command::FlatpakExports { .. }
        | Command::FlatpakUpdate { .. } => {
            unreachable!("handled before the settings")
        }
    }
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(cli::service::failure_code(&e))
        }
    }
}

use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Context, Result};
use directories::ProjectDirs;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::writer::MakeWriterExt;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

/// Per-user folders. A profile (see `ipc::PROFILE_ENV`) gets its own set.
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    pub fn new() -> Result<Self> {
        let app = match ipc::profile() {
            Some(p) => format!("HA Desktop POC ({p})"),
            None => "HA Desktop POC".to_string(),
        };
        let dirs = ProjectDirs::from("io.github", "abb848", &app)
            .context("no home folder for this user")?;
        let paths = Self {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_local_dir().to_path_buf(),
        };
        std::fs::create_dir_all(&paths.config_dir)?;
        std::fs::create_dir_all(paths.log_dir())?;
        Ok(paths)
    }

    pub fn settings_file(&self) -> PathBuf {
        self.config_dir.join("settings.json")
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn metrics_file(&self) -> PathBuf {
        self.data_dir.join("metrics.jsonl")
    }
}

pub fn init_logging(paths: &Paths) -> Result<()> {
    let path = paths.log_dir().join("engine.log");
    let too_big = std::fs::metadata(&path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false);
    let file: File = OpenOptions::new()
        .create(true)
        .append(!too_big)
        .write(true)
        .truncate(too_big)
        .open(&path)?;
    let filter = EnvFilter::try_from_env("HA_DESKTOP_POC_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(Mutex::new(file).and(std::io::stderr))
        .init();
    Ok(())
}

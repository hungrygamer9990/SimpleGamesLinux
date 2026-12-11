//! The launcher's own log: kept in memory for the Log console and written to
//! `logs/launcher.log` (the previous run's log is kept as `launcher.log.old`).

use std::collections::VecDeque;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

/// Lines kept in memory for the console.
const MAX_LINES: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn tag(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Line {
    /// Seconds since the launcher started.
    pub secs: f64,
    pub level: Level,
    pub text: String,
}

impl Line {
    pub fn stamp(&self) -> String {
        let total = self.secs as u64;
        format!(
            "{:02}:{:02}:{:02}.{}",
            total / 3600,
            (total / 60) % 60,
            total % 60,
            ((self.secs.fract()) * 10.0) as u32
        )
    }
}

struct Inner {
    start: Instant,
    lines: VecDeque<Line>,
    /// Every line ever logged (also counts lines dropped from memory).
    total: u64,
    errors: u64,
    file: Option<File>,
    path: Option<PathBuf>,
}

fn inner() -> &'static Mutex<Inner> {
    static LOG: OnceLock<Mutex<Inner>> = OnceLock::new();
    LOG.get_or_init(|| {
        Mutex::new(Inner {
            start: Instant::now(),
            lines: VecDeque::new(),
            total: 0,
            errors: 0,
            file: None,
            path: None,
        })
    })
}

/// Starts writing to `<logs_dir>/launcher.log`, and logs panics too.
pub fn init(logs_dir: &Path) {
    let path = logs_dir.join("launcher.log");
    let _ = std::fs::create_dir_all(logs_dir);
    let _ = std::fs::rename(&path, logs_dir.join("launcher.log.old"));
    let file = File::create(&path).ok();
    {
        let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
        g.file = file;
        g.path = Some(path);
        // Lines logged before the file was open.
        let early: Vec<String> = g.lines.iter().map(format_line).collect();
        if let Some(f) = g.file.as_mut() {
            for l in early {
                let _ = writeln!(f, "{l}");
            }
        }
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        error(format!("panic: {info}"));
        prev(info);
    }));
    info(format!(
        "SimpleGamesLinux {} started (unix time {})",
        env!("CARGO_PKG_VERSION"),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    ));
}

fn format_line(l: &Line) -> String {
    format!("[{}] {:<5} {}", l.stamp(), l.level.tag(), l.text)
}

pub fn log(level: Level, text: impl Into<String>) {
    let text = text.into();
    let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
    let line = Line {
        secs: g.start.elapsed().as_secs_f64(),
        level,
        text,
    };
    let formatted = format_line(&line);
    eprintln!("{formatted}");
    if let Some(f) = g.file.as_mut() {
        let _ = writeln!(f, "{formatted}");
    }
    g.total += 1;
    if level == Level::Error {
        g.errors += 1;
    }
    g.lines.push_back(line);
    while g.lines.len() > MAX_LINES {
        g.lines.pop_front();
    }
}

pub fn info(text: impl Into<String>) {
    log(Level::Info, text);
}

pub fn warn(text: impl Into<String>) {
    log(Level::Warn, text);
}

pub fn error(text: impl Into<String>) {
    log(Level::Error, text);
}

/// (lines logged so far, errors logged so far): cheap, for badges and change checks.
pub fn counts() -> (u64, u64) {
    let g = inner().lock().unwrap_or_else(|e| e.into_inner());
    (g.total, g.errors)
}

/// A copy of the lines in memory.
pub fn snapshot() -> Vec<Line> {
    let g = inner().lock().unwrap_or_else(|e| e.into_inner());
    g.lines.iter().cloned().collect()
}

/// Empties the console (the file keeps everything).
pub fn clear() {
    let mut g = inner().lock().unwrap_or_else(|e| e.into_inner());
    g.lines.clear();
}

pub fn file_path() -> Option<PathBuf> {
    inner()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .path
        .clone()
}

/// All lines in memory as plain text (for Copy).
pub fn as_text() -> String {
    let g = inner().lock().unwrap_or_else(|e| e.into_inner());
    g.lines.iter().map(format_line).collect::<Vec<_>>().join("\n")
}

//! The window: Library, Updates and Settings tabs.

use crate::art;
use crate::deps;
use crate::launch::{self, LaunchEnv};
use crate::model::*;
use crate::paths::Paths;
use crate::proton::{self, Flavor, ProtonInstall, ProtonKind, Resolved};
use crate::saves::{self, SaveCandidate};
use crate::scan::{self, DownloadFind, ExeType};
use crate::selfupdate::{self, AppRelease, InstallKind};
use crate::steam;
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, RichText, Sense, Vec2};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const ACCENT: Color32 = Color32::from_rgb(102, 192, 244);
const ERROR: Color32 = Color32::from_rgb(235, 100, 100);
const OK: Color32 = Color32::from_rgb(120, 210, 130);
const CARD_W: f32 = 160.0;
const CARD_IMG_H: f32 = 240.0;

/// Results coming back from background threads.
enum Msg {
    Scanned(scan::ScanOutput),
    Art(String, Option<PathBuf>),
    Latest(Flavor, Result<proton::Release, String>),
    Progress(Flavor, u64, u64),
    Installed(Flavor, Result<PathBuf, String>),
    ProtonRemoved(Result<String, String>),
    Exited {
        id: String,
        secs: u64,
        code: Option<i32>,
    },
    InstallerDone {
        prefix: PathBuf,
        name: String,
    },
    DepsDone(Result<(), String>),
    Picked(Pick, Option<PathBuf>),
    SavesFound {
        id: String,
        /// Searched by itself after the first run (stay quiet if nothing turns up).
        auto: bool,
        found: Vec<SaveCandidate>,
    },
    SavesImported {
        id: String,
        result: Result<u64, String>,
    },
    /// The launcher's own newest release; `auto` when checked by itself at startup.
    AppLatest(Result<AppRelease, String>, bool),
    AppProgress(u64, u64),
    AppUpdated(Result<String, String>),
}

#[derive(Clone)]
enum Pick {
    AddGame,
    Art(String),
    ScanFolder,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Library,
    Updates,
    Settings,
}

/// The newest release of a downloadable Proton, and any download in progress.
#[derive(Default)]
struct ReleaseState {
    latest: Option<Result<proton::Release, String>>,
    checking: bool,
    progress: Option<(u64, u64)>,
}

/// The launcher's own updates.
struct SelfUpdate {
    /// This program's path, read at startup (after an update, Linux reports the old,
    /// replaced file as "(deleted)").
    exe: Option<PathBuf>,
    kind: InstallKind,
    latest: Option<Result<AppRelease, String>>,
    checking: bool,
    progress: Option<(u64, u64)>,
    /// Set once a new version is in place: restarting the launcher starts it.
    installed: Option<String>,
}

/// Saves found for a game in other prefixes, waiting for the user to pick.
struct SavePrompt {
    id: String,
    found: Vec<SaveCandidate>,
    selected: Vec<bool>,
}

/// An installer that's running.
struct Install {
    name: String,
    prefix: PathBuf,
    /// The folder the installer sits in, and what Downloads held when it started, so
    /// files it unpacks next to itself don't turn into prompts afterwards.
    folder: PathBuf,
    downloads_before: HashSet<PathBuf>,
    top_dirs_before: HashSet<PathBuf>,
}

struct AddDialog {
    path: String,
    name: String,
    error: Option<String>,
}

struct PropsDialog {
    id: String,
    name: String,
    args: String,
    runner: RunnerChoice,
    error: Option<String>,
}

/// What a click on a game card asked for (handled after drawing).
enum CardAction {
    Play(String),
    Props(String),
    OpenFolder(String),
    ChooseArt(String),
    RefreshArt(String),
    Remove(String),
}

/// Snapshot of what a card needs, so drawing doesn't borrow the library.
struct CardView {
    id: String,
    name: String,
    subtitle: String,
    art: Option<PathBuf>,
    running: bool,
    missing: bool,
}

pub struct App {
    paths: Paths,
    lib: Library,
    dirty: bool,
    tab: Tab,
    search: String,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    art_tx: Sender<art::ArtJob>,
    art_pending: HashSet<String>,
    steam_roots: Vec<PathBuf>,
    protons: Vec<ProtonInstall>,
    deps: Vec<deps::Dep>,
    distro: deps::Distro,
    env: LaunchEnv,
    scanning: bool,
    running: HashMap<String, Instant>,
    installing: Vec<Install>,
    prompts: VecDeque<DownloadFind>,
    status: Option<(String, bool, Instant)>,
    releases: HashMap<Flavor, ReleaseState>,
    /// Set on first start with no Proton at all: install this one once its release is known.
    auto_install: Option<Flavor>,
    save_prompt: Option<SavePrompt>,
    update: SelfUpdate,
    /// Games whose saves are being searched for or copied right now.
    saves_busy: HashSet<String>,
    deps_busy: bool,
    confirm_remove_proton: Option<String>,
    add: Option<AddDialog>,
    props: Option<PropsDialog>,
    last_downloads_check: Instant,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        egui_extras::install_image_loaders(&ctx);
        ctx.set_theme(egui::Theme::Dark);
        ctx.all_styles_mut(|style| {
            style.spacing.item_spacing = Vec2::new(8.0, 6.0);
            style.spacing.button_padding = Vec2::new(10.0, 5.0);
            style.visuals.selection.bg_fill = Color32::from_rgb(40, 100, 150);
            style.visuals.hyperlink_color = ACCENT;
        });

        let paths = Paths::new();
        let lib = Library::load(&paths.library_file);
        let steam_roots = steam::steam_roots(&paths.home);
        let (tx, rx) = channel();
        let art_tx = {
            let tx = tx.clone();
            let ctx = ctx.clone();
            art::spawn_worker(paths.clone(), steam_roots.clone(), move |id, art| {
                let _ = tx.send(Msg::Art(id, art));
                ctx.request_repaint();
            })
        };
        let env = LaunchEnv {
            paths: paths.clone(),
            steam_root: steam_roots.first().cloned(),
            umu: deps::which("umu-run"),
        };
        let mut app = App {
            protons: proton::detect(&steam_roots, &paths.tools),
            deps: deps::check(),
            distro: deps::detect_distro(),
            paths,
            lib,
            dirty: false,
            tab: Tab::Library,
            search: String::new(),
            tx,
            rx,
            ctx,
            art_tx,
            art_pending: HashSet::new(),
            steam_roots,
            env,
            scanning: false,
            running: HashMap::new(),
            installing: Vec::new(),
            prompts: VecDeque::new(),
            status: None,
            releases: HashMap::new(),
            auto_install: None,
            save_prompt: None,
            update: {
                let exe = std::env::current_exe().ok();
                SelfUpdate {
                    kind: exe
                        .as_deref()
                        .map(|e| InstallKind::detect(e, &dirs::home_dir().unwrap_or_default()))
                        .unwrap_or(InstallKind::Dev),
                    exe,
                    latest: None,
                    checking: false,
                    progress: None,
                    installed: None,
                }
            },
            saves_busy: HashSet::new(),
            deps_busy: false,
            confirm_remove_proton: None,
            add: None,
            props: None,
            last_downloads_check: Instant::now(),
        };
        let need_art: Vec<String> = app
            .lib
            .games
            .iter()
            .filter(|g| !g.art_checked || g.art.as_ref().is_some_and(|a| !a.exists()))
            .map(|g| g.id.clone())
            .collect();
        for id in need_art {
            app.queue_art(&id);
        }
        if app.lib.settings.scan_on_start || app.lib.games.is_empty() {
            app.start_scan();
        }
        // Look for a new version of the launcher at most every 6 hours (the Snap Store
        // updates snaps itself).
        let s = &app.lib.settings;
        if s.auto_update
            && app.update.kind != InstallKind::Snap
            && now_secs().saturating_sub(s.last_update_check) >= 6 * 3600
        {
            app.check_app_update(true);
        }
        // First start with no Proton anywhere (snap installs never run install.sh):
        // download one so Windows games work out of the box.
        if app.protons.is_empty() && !app.lib.settings.proton_setup_done {
            let flavor = Flavor::preferred(app.env.umu.is_some());
            app.auto_install = Some(flavor);
            app.check_release(flavor);
        }
        app
    }

    // ---------- helpers ----------

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some((text.into(), error, Instant::now()));
    }

    fn save(&mut self) {
        if let Err(e) = self.lib.save(&self.paths.library_file) {
            self.set_status(format!("Couldn't save your library: {e}"), true);
        }
        self.dirty = false;
    }

    fn wine_available(&self) -> bool {
        self.deps.iter().any(|d| d.command == "wine" && d.present)
    }

    fn resolve(&self, choice: &RunnerChoice) -> Option<Resolved> {
        proton::resolve(
            choice,
            &self.lib.settings.default_runner,
            &self.protons,
            self.wine_available(),
            self.env.umu.is_some(),
        )
    }

    fn refresh_tools(&mut self) {
        self.protons = proton::detect(&self.steam_roots, &self.paths.tools);
        self.deps = deps::check();
        self.env.umu = deps::which("umu-run");
    }

    fn queue_art(&mut self, id: &str) {
        let Some(g) = self.lib.get(id) else { return };
        if !self.art_pending.insert(id.to_string()) {
            return;
        }
        let _ = self.art_tx.send(art::ArtJob {
            id: g.id.clone(),
            name: g.name.clone(),
            kind: g.kind.clone(),
            online: self.lib.settings.online_art,
        });
    }

    fn set_art(&mut self, id: &str, art: Option<PathBuf>) {
        let art_dir = self.paths.art.clone();
        if let Some(g) = self.lib.get_mut(id) {
            // Only replace (and delete) the old picture when there's a new one;
            // a failed lookup keeps what the game already had.
            if let Some(new) = &art {
                if let Some(old) = &g.art
                    && old.starts_with(&art_dir)
                    && old != new
                {
                    let _ = std::fs::remove_file(old);
                }
                g.art = art;
            } else if g.art.as_ref().is_some_and(|a| !a.exists()) {
                g.art = None;
            }
            g.art_checked = true;
            self.dirty = true;
        }
    }

    /// Runs a thread and wakes the UI with its result.
    fn spawn(&self, job: impl FnOnce() -> Msg + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(job());
            ctx.request_repaint();
        });
    }

    fn pick_file(&self, pick: Pick, title: &str, image: bool) {
        let title = title.to_string();
        let start = self.paths.home.clone();
        self.spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title(title).set_directory(start);
            let path = match pick {
                Pick::ScanFolder => dialog.pick_folder(),
                _ => {
                    if image {
                        dialog = dialog.add_filter("Images", &["png", "jpg", "jpeg", "ico", "bmp"]);
                    }
                    dialog.pick_file()
                }
            };
            Msg::Picked(pick, path)
        });
    }

    // ---------- scanning & Downloads ----------

    fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        self.scanning = true;
        let cfg = scan::ScanConfig {
            paths: self.paths.clone(),
            steam_roots: self.steam_roots.clone(),
            extra_dirs: self.lib.settings.extra_scan_dirs.clone(),
            watch_downloads: self.lib.settings.watch_downloads,
            skip_prefixes: self.installing.iter().map(|i| i.prefix.clone()).collect(),
        };
        self.spawn(move || Msg::Scanned(scan::scan(&cfg)));
    }

    fn on_scanned(&mut self, out: scan::ScanOutput) {
        self.scanning = false;
        // Forget scanned games that were uninstalled.
        let steam_now: HashSet<&str> = out
            .games
            .iter()
            .filter(|g| matches!(g.kind, GameKind::Steam { .. }))
            .map(|g| g.id.as_str())
            .collect();
        let before = self.lib.games.len();
        self.lib.games.retain(|g| match g.source {
            Source::Steam => steam_now.contains(g.id.as_str()),
            Source::Scanned => !g.is_missing(),
            _ => true,
        });
        let removed = before - self.lib.games.len();
        let mut added = Vec::new();
        for g in out.games {
            let id = g.id.clone();
            if self.lib.add(g) {
                added.push(id);
            }
        }
        for id in &added {
            self.queue_art(id);
        }
        for f in out.downloads {
            self.consider_download(f);
        }
        self.dirty |= removed > 0 || !added.is_empty();
        self.refresh_tools();
        let msg = match added.len() {
            0 => "Scan finished. No new games found.".to_string(),
            1 => "Scan finished. Found 1 new game.".to_string(),
            n => format!("Scan finished. Found {n} new games."),
        };
        self.set_status(msg, false);
    }

    fn consider_download(&mut self, f: DownloadFind) {
        if self.lib.asked_downloads.contains(&f.path)
            || self.prompts.iter().any(|p| p.path == f.path)
            || (!f.is_installer && self.lib.contains(&id_for_path(&f.path)))
        {
            return;
        }
        self.prompts.push_back(f);
    }

    fn check_downloads(&mut self) {
        self.last_downloads_check = Instant::now();
        // Paused while an installer runs: it may be unpacking files into Downloads.
        if !self.lib.settings.watch_downloads || !self.installing.is_empty() {
            return;
        }
        for f in scan::scan_downloads(&self.paths.downloads(), scan::SETTLE_TIME) {
            self.consider_download(f);
        }
    }

    fn answer_prompt(&mut self, accept: bool) {
        let Some(f) = self.prompts.pop_front() else {
            return;
        };
        self.lib.asked_downloads.insert(f.path.clone());
        self.dirty = true;
        if !accept {
            return;
        }
        if f.is_installer {
            self.run_installer(&f.path, &f.name);
        } else {
            let id = id_for_path(&f.path);
            let game = Game::new(
                id.clone(),
                f.name.clone(),
                match f.ty {
                    ExeType::Windows => GameKind::Windows {
                        prefix: self.paths.new_prefix(&id),
                        exe: f.path.clone(),
                    },
                    ExeType::Native => GameKind::Native {
                        exe: f.path.clone(),
                    },
                },
                Source::Downloads,
            );
            self.lib.ignored.remove(&id);
            if self.lib.add(game) {
                self.queue_art(&id);
                self.set_status(format!("Added {} to your library.", f.name), false);
            }
        }
    }

    // ---------- launching ----------

    fn play(&mut self, id: &str) {
        let Some(game) = self.lib.get(id).cloned() else {
            return;
        };
        if self.running.contains_key(id) {
            self.set_status(format!("{} is already running.", game.name), false);
            return;
        }
        if game.is_missing() {
            self.set_status(
                format!(
                    "{}'s files are gone. Remove it, or fix its location in Properties.",
                    game.name
                ),
                true,
            );
            return;
        }
        let args = launch::split_args(&game.args);
        let cmd = match &game.kind {
            GameKind::Steam { appid } => {
                let mut cmd = launch::steam_uri_command(&format!("steam://rungameid/{appid}"));
                cmd.stdout(Stdio::null()).stderr(Stdio::null());
                match cmd.spawn() {
                    Ok(mut child) => {
                        std::thread::spawn(move || child.wait());
                        self.set_status(format!("Starting {} through Steam…", game.name), false);
                        self.mark_played(id);
                    }
                    Err(e) => self.set_status(format!("Couldn't start Steam: {e}"), true),
                }
                return;
            }
            GameKind::Native { exe } => Ok(launch::native_command(exe, &args)),
            GameKind::Windows { exe, prefix } => match self.resolve(&game.runner) {
                Some(runner) => launch::windows_command(&self.env, exe, &args, prefix, &runner, id),
                None => Err("No Proton or Wine found. Get one from the Updates tab.".to_string()),
            },
        };
        let log = self.paths.logs.join(format!("{id}.log"));
        match cmd.and_then(|cmd| launch::spawn_logged(cmd, &log)) {
            Ok(mut child) => {
                self.running.insert(id.to_string(), Instant::now());
                self.mark_played(id);
                self.set_status(format!("Starting {}…", game.name), false);
                let id = id.to_string();
                let started = Instant::now();
                self.spawn(move || {
                    let code = child.wait().ok().and_then(|s| s.code());
                    Msg::Exited {
                        id,
                        secs: started.elapsed().as_secs(),
                        code,
                    }
                });
            }
            Err(e) => self.set_status(format!("Couldn't start {}: {e}", game.name), true),
        }
    }

    fn mark_played(&mut self, id: &str) {
        if let Some(g) = self.lib.get_mut(id) {
            g.last_played = Some(now_secs());
            self.dirty = true;
        }
    }

    fn on_exited(&mut self, id: String, secs: u64, code: Option<i32>) {
        self.running.remove(&id);
        let Some(g) = self.lib.get_mut(&id) else {
            return;
        };
        g.playtime_secs += secs;
        let name = g.name.clone();
        // After a Windows game's first run its prefix exists, so saves from other
        // prefixes can be offered (once, by itself; Properties → Find saves any time).
        let look_for_saves = !g.saves_checked && matches!(g.kind, GameKind::Windows { .. });
        if look_for_saves {
            g.saves_checked = true;
        }
        self.dirty = true;
        if look_for_saves {
            let _ = self.find_saves(&id, true);
        }
        if code != Some(0) && secs < 15 {
            self.set_status(
                format!(
                    "{name} closed right away (exit code {}). Its log is in Properties → Open log.",
                    code.map_or("unknown".into(), |c| c.to_string())
                ),
                true,
            );
        } else {
            self.set_status(
                format!("{name} closed after {}.", fmt_duration(secs)),
                false,
            );
        }
    }

    // ---------- saves from other prefixes ----------

    /// Looks for the game's saves in other Wine/Proton prefixes in the background.
    /// Errors are for the Properties dialog; `auto` searches stay quiet.
    fn find_saves(&mut self, id: &str, auto: bool) -> Result<(), String> {
        let Some(game) = self.lib.get(id) else {
            return Err("That game isn't in your library anymore.".into());
        };
        let (GameKind::Windows { exe, prefix }, false) = (&game.kind, self.saves_busy.contains(id))
        else {
            return Ok(());
        };
        if !prefix.join("drive_c").is_dir() {
            return Err("Start the game once first so its Windows prefix gets created, then look for saves.".into());
        }
        let req = saves::SearchRequest {
            name: game.name.clone(),
            exe: exe.clone(),
            prefix: prefix.clone(),
        };
        let names: HashMap<String, String> = self
            .lib
            .games
            .iter()
            .map(|g| (g.id.clone(), g.name.clone()))
            .collect();
        let paths = self.paths.clone();
        let roots = self.steam_roots.clone();
        let extra = self.lib.settings.extra_scan_dirs.clone();
        let id = id.to_string();
        self.saves_busy.insert(id.clone());
        if !auto {
            self.set_status(
                format!(
                    "Looking for {}'s saves in your other Wine and Proton prefixes…",
                    req.name
                ),
                false,
            );
        }
        self.spawn(move || {
            let others = saves::other_prefixes(&paths, &roots, &names, &extra);
            Msg::SavesFound {
                id,
                auto,
                found: saves::find(&req, &others),
            }
        });
        Ok(())
    }

    fn on_saves_found(&mut self, id: String, auto: bool, found: Vec<SaveCandidate>) {
        self.saves_busy.remove(&id);
        let name = self
            .lib
            .get(&id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        if found.is_empty() {
            if !auto {
                self.set_status(
                    format!(
                        "No saves for {name} turned up in your other Wine and Proton prefixes."
                    ),
                    false,
                );
            }
            return;
        }
        if self.save_prompt.is_some() {
            return;
        }
        self.save_prompt = Some(SavePrompt {
            id,
            selected: saves::default_selection(&found),
            found,
        });
    }

    fn save_dialog(&mut self, ctx: &egui::Context) {
        let Some(prompt) = self.save_prompt.as_mut() else {
            return;
        };
        let name = self
            .lib
            .get(&prompt.id)
            .map(|g| g.name.clone())
            .unwrap_or_default();
        let running = self.running.contains_key(&prompt.id);
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("save-prompt")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new(format!("Saves for {name} found")).size(18.0).strong());
            ui.add_space(4.0);
            ui.label("These look like this game's saves, left in other Wine or Proton setups. Copy the ones you want into the game's own prefix:");
            ui.add_space(6.0);
            for (c, on) in prompt.found.iter().zip(prompt.selected.iter_mut()) {
                ui.horizontal(|ui| {
                    ui.checkbox(on, RichText::new(&c.prefix_label).strong());
                });
                ui.indent(c.source.display().to_string(), |ui| {
                    ui.add(egui::Label::new(RichText::new(c.rel.display().to_string()).small()).truncate());
                    ui.label(RichText::new(format!(
                        "{} file{} · {} · last changed {}",
                        c.files,
                        if c.files == 1 { "" } else { "s" },
                        fmt_size(c.bytes),
                        fmt_date(c.modified)
                    )).small().weak());
                });
                ui.add_space(2.0);
            }
            ui.add_space(4.0);
            ui.label(RichText::new("Anything already at the same spot in this game's prefix is kept, renamed to \"… .before-import-…\" next to it.").small().weak());
            if running {
                ui.label(RichText::new(format!("Close {name} first: it could overwrite the imported saves.")).color(ERROR));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let any = prompt.selected.iter().any(|s| *s);
                if ui.add_enabled(any && !running, egui::Button::new(RichText::new("Import selected").strong())).clicked() {
                    answer = Some(true);
                }
                if ui.button("Not now").clicked() {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => {
                let prompt = self.save_prompt.take().unwrap();
                let picked: Vec<SaveCandidate> = prompt
                    .found
                    .into_iter()
                    .zip(prompt.selected)
                    .filter_map(|(c, on)| on.then_some(c))
                    .collect();
                // Two picks for the same spot would overwrite each other; the first
                // (best match) wins.
                let mut spots = HashSet::new();
                let picked: Vec<SaveCandidate> = picked
                    .into_iter()
                    .filter(|c| spots.insert(c.dest.clone()))
                    .collect();
                let id = prompt.id;
                self.saves_busy.insert(id.clone());
                self.spawn(move || {
                    let mut copied = 0;
                    for c in &picked {
                        match saves::import(c) {
                            Ok(n) => copied += n,
                            Err(e) => return Msg::SavesImported { id, result: Err(e) },
                        }
                    }
                    Msg::SavesImported {
                        id,
                        result: Ok(copied),
                    }
                });
            }
            Some(false) => self.save_prompt = None,
            None => {}
        }
    }

    fn run_installer(&mut self, installer: &Path, name: &str) {
        let Some(runner) = self.resolve(&RunnerChoice::Auto) else {
            self.set_status(
                "Can't run the installer: no Proton or Wine found. Get one from the Updates tab.",
                true,
            );
            return;
        };
        let id = id_for_path(installer);
        let prefix = self.paths.new_prefix(&id);
        let log = self.paths.logs.join(format!("install-{id}.log"));
        let cmd = launch::windows_command(&self.env, installer, &[], &prefix, &runner, &id);
        match cmd.and_then(|c| launch::spawn_logged(c, &log)) {
            Ok(mut child) => {
                let downloads = self.paths.downloads();
                self.installing.push(Install {
                    name: name.to_string(),
                    prefix: prefix.clone(),
                    folder: installer.parent().unwrap_or(&downloads).to_path_buf(),
                    downloads_before: scan::scan_downloads(&downloads, Duration::ZERO)
                        .into_iter()
                        .map(|f| f.path)
                        .collect(),
                    top_dirs_before: top_dirs(&downloads),
                });
                self.set_status(
                    format!("Installing {name} with {}. Finish the installer window; the game shows up here when it's done.", runner.label()),
                    false,
                );
                let name = name.to_string();
                self.spawn(move || {
                    let _ = child.wait();
                    launch::wait_for_prefix(&prefix, &runner);
                    Msg::InstallerDone { prefix, name }
                });
            }
            Err(e) => self.set_status(format!("Couldn't start the installer: {e}"), true),
        }
    }

    fn on_installer_done(&mut self, prefix: PathBuf, name: String) {
        if let Some(pos) = self.installing.iter().position(|i| i.prefix == prefix) {
            let install = self.installing.remove(pos);
            self.forget_installer_leftovers(&install);
        }
        if self.installing.is_empty() {
            self.check_downloads();
        }
        let found = scan::scan_prefix(&prefix, Source::Installed);
        let mut added = Vec::new();
        for g in found {
            let id = g.id.clone();
            self.lib.ignored.remove(&id);
            if self.lib.add(g) {
                added.push(id);
            }
        }
        for id in &added {
            self.queue_art(id);
        }
        self.dirty = true;
        if added.is_empty() {
            self.set_status(
                format!(
                    "The {name} installer closed, but no game turned up. If it did install, use Add game and pick its .exe under {}",
                    prefix.join("drive_c").display()
                ),
                true,
            );
        } else {
            self.set_status(format!("{name} is installed and in your library."), false);
        }
    }

    /// Files that appeared in Downloads during an install, inside the installer's own
    /// folder or in a folder it created, are its unpacked parts: never ask about them.
    fn forget_installer_leftovers(&mut self, install: &Install) {
        let downloads = self.paths.downloads();
        let leftovers: Vec<PathBuf> = scan::scan_downloads(&downloads, Duration::ZERO)
            .into_iter()
            .map(|f| f.path)
            .filter(|p| !install.downloads_before.contains(p))
            .filter(|p| {
                let in_installer_folder =
                    install.folder != downloads && p.starts_with(&install.folder);
                let in_new_folder = p
                    .strip_prefix(&downloads)
                    .ok()
                    .and_then(|rel| rel.components().next())
                    .map(|first| downloads.join(first))
                    .is_some_and(|top| top.is_dir() && !install.top_dirs_before.contains(&top));
                in_installer_folder || in_new_folder
            })
            .collect();
        for p in leftovers {
            self.prompts.retain(|f| f.path != p);
            self.lib.asked_downloads.insert(p);
            self.dirty = true;
        }
    }

    // ---------- background results ----------

    fn process_messages(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Scanned(out) => self.on_scanned(out),
                Msg::Art(id, art) => {
                    self.art_pending.remove(&id);
                    self.set_art(&id, art);
                }
                Msg::Latest(flavor, r) => {
                    let state = self.releases.entry(flavor).or_default();
                    state.checking = false;
                    state.latest = Some(r.clone());
                    match r {
                        Err(e) => {
                            self.auto_install = None;
                            self.set_status(
                                format!("Couldn't check for {} updates: {e}", flavor.label()),
                                true,
                            );
                        }
                        Ok(rel) if self.auto_install == Some(flavor) => {
                            self.auto_install = None;
                            self.set_status(
                                format!(
                                    "No Proton found, so downloading {} ({} MB) for your Windows games. Progress is in the Updates tab.",
                                    rel.tag,
                                    rel.size / 1_048_576
                                ),
                                false,
                            );
                            self.install_release(rel);
                        }
                        Ok(_) => {}
                    }
                }
                Msg::Progress(flavor, done, total) => {
                    self.releases.entry(flavor).or_default().progress = Some((done, total));
                }
                Msg::Installed(flavor, r) => {
                    self.releases.entry(flavor).or_default().progress = None;
                    self.refresh_tools();
                    match r {
                        Ok(dir) => {
                            self.lib.settings.proton_setup_done = true;
                            self.dirty = true;
                            self.set_status(
                                format!(
                                    "Installed {}.",
                                    dir.file_name().unwrap_or_default().to_string_lossy()
                                ),
                                false,
                            )
                        }
                        Err(e) => {
                            self.set_status(format!("{} install failed: {e}", flavor.label()), true)
                        }
                    }
                }
                Msg::ProtonRemoved(r) => {
                    self.refresh_tools();
                    match r {
                        Ok(name) => self.set_status(format!("Removed {name}."), false),
                        Err(e) => self.set_status(format!("Couldn't remove it: {e}"), true),
                    }
                }
                Msg::Exited { id, secs, code } => self.on_exited(id, secs, code),
                Msg::InstallerDone { prefix, name } => self.on_installer_done(prefix, name),
                Msg::DepsDone(r) => {
                    self.deps_busy = false;
                    self.refresh_tools();
                    match r {
                        Ok(()) => self.set_status("System software installed.", false),
                        Err(e) => self.set_status(e, true),
                    }
                }
                Msg::Picked(pick, path) => self.on_picked(pick, path),
                Msg::SavesFound { id, auto, found } => self.on_saves_found(id, auto, found),
                Msg::AppLatest(r, auto) => {
                    self.update.checking = false;
                    self.lib.settings.last_update_check = now_secs();
                    self.dirty = true;
                    match &r {
                        Ok(rel) if rel.is_newer() => {
                            if auto && self.update.kind.why_not().is_none() {
                                self.set_status(
                                    format!("Updating SimpleGamesLinux to {}…", rel.tag),
                                    false,
                                );
                                self.install_app_update(rel.clone());
                            } else if auto {
                                self.set_status(
                                    format!(
                                        "SimpleGamesLinux {} is out. {}",
                                        rel.tag,
                                        self.update.kind.why_not().unwrap_or_default()
                                    ),
                                    false,
                                );
                            }
                        }
                        Ok(_) => {}
                        // A failed check by itself stays quiet; the Updates tab shows it.
                        Err(e) if !auto => self
                            .set_status(format!("Couldn't check for launcher updates: {e}"), true),
                        Err(_) => {}
                    }
                    self.update.latest = Some(r);
                }
                Msg::AppProgress(done, total) => self.update.progress = Some((done, total)),
                Msg::AppUpdated(r) => {
                    self.update.progress = None;
                    match r {
                        Ok(tag) => {
                            self.set_status(
                                format!("SimpleGamesLinux {tag} is installed. Restart the launcher to use it."),
                                false,
                            );
                            self.update.installed = Some(tag);
                        }
                        Err(e) => self.set_status(format!("Launcher update failed: {e}"), true),
                    }
                }
                Msg::SavesImported { id, result } => {
                    self.saves_busy.remove(&id);
                    let name = self
                        .lib
                        .get(&id)
                        .map(|g| g.name.clone())
                        .unwrap_or_default();
                    match result {
                        Ok(n) => self.set_status(
                            format!(
                                "Imported {n} save file{} into {name}'s prefix.",
                                if n == 1 { "" } else { "s" }
                            ),
                            false,
                        ),
                        Err(e) => {
                            self.set_status(format!("Couldn't import {name}'s saves: {e}"), true)
                        }
                    }
                }
            }
        }
    }

    fn on_picked(&mut self, pick: Pick, path: Option<PathBuf>) {
        let Some(path) = path else { return };
        match pick {
            Pick::AddGame => {
                let name = suggest_name(&path);
                if let Some(add) = &mut self.add {
                    add.path = path.display().to_string();
                    add.name = name;
                    add.error = None;
                }
            }
            Pick::Art(id) => {
                let base = self.paths.art.join(format!("{id}-custom-{}", now_secs()));
                match art::import_image(&path, &base) {
                    Some(art) => self.set_art(&id, Some(art)),
                    None => {
                        self.set_status("That file isn't an image SimpleGamesLinux can read.", true)
                    }
                }
            }
            Pick::ScanFolder => {
                if !self.lib.settings.extra_scan_dirs.contains(&path) {
                    self.lib.settings.extra_scan_dirs.push(path);
                    self.dirty = true;
                    self.start_scan();
                }
            }
        }
    }

    // ---------- UI ----------

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("SimpleGamesLinux")
                    .size(18.0)
                    .strong()
                    .color(ACCENT),
            );
            ui.add_space(16.0);
            for (tab, label) in [
                (Tab::Library, "Library"),
                (Tab::Updates, "Updates"),
                (Tab::Settings, "Settings"),
            ] {
                if ui
                    .selectable_label(self.tab == tab, RichText::new(label).size(15.0))
                    .clicked()
                {
                    self.tab = tab;
                }
            }
            if self.tab == Tab::Library {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let scan = ui.add_enabled(!self.scanning, egui::Button::new("⟳ Scan"));
                    if scan
                        .on_hover_text("Look for games in the usual folders, Steam and Downloads")
                        .clicked()
                    {
                        self.start_scan();
                    }
                    if ui.button("➕ Add game").clicked() {
                        self.add = Some(AddDialog {
                            path: String::new(),
                            name: String::new(),
                            error: None,
                        });
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text("🔍 Search")
                            .desired_width(180.0),
                    );
                });
            }
        });
        ui.add_space(4.0);
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.scanning {
                ui.spinner();
                ui.label("Scanning for games…");
                ui.separator();
            }
            for install in &self.installing {
                ui.spinner();
                ui.label(format!("Installing {}", install.name));
                ui.separator();
            }
            if !self.running.is_empty() {
                let names: Vec<String> = self
                    .running
                    .keys()
                    .filter_map(|id| self.lib.get(id).map(|g| g.name.clone()))
                    .collect();
                ui.label(RichText::new(format!("▶ Running: {}", names.join(", "))).color(OK));
                ui.separator();
            }
            if let Some(tag) = self.update.installed.clone()
                && ui
                    .add_enabled(
                        self.running.is_empty(),
                        egui::Button::new(
                            RichText::new(format!("⟳ Restart for {tag}")).color(ACCENT),
                        ),
                    )
                    .on_disabled_hover_text("Close your running games first")
                    .clicked()
            {
                self.restart();
            }
            if let Some((text, error, at)) = &self.status {
                let faded = at.elapsed() > Duration::from_secs(20);
                let color = match (error, faded) {
                    (true, false) => ERROR,
                    (_, true) => ui.visuals().weak_text_color(),
                    _ => ui.visuals().text_color(),
                };
                ui.add(egui::Label::new(RichText::new(text).color(color)).truncate());
            }
        });
    }

    fn library_tab(&mut self, ui: &mut egui::Ui) {
        if self.lib.games.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.label(RichText::new("No games yet").size(22.0).strong());
                ui.add_space(6.0);
                ui.label("Scan looks in ~/Games, your Steam library, Wine prefixes and Downloads.");
                ui.label("Or add any Windows .exe or Linux program yourself.");
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 210.0).max(0.0) / 2.0);
                    if ui
                        .add_enabled(!self.scanning, egui::Button::new("⟳ Scan for games"))
                        .clicked()
                    {
                        self.start_scan();
                    }
                    if ui.button("➕ Add game").clicked() {
                        self.add = Some(AddDialog {
                            path: String::new(),
                            name: String::new(),
                            error: None,
                        });
                    }
                });
            });
            return;
        }

        let query = normalize(&self.search);
        let mut games: Vec<&Game> = self
            .lib
            .games
            .iter()
            .filter(|g| query.is_empty() || normalize(&g.name).contains(&query))
            .collect();
        // Alphabetical, so cards never move under the cursor (a double-click on a
        // "recent first" grid would start a second game).
        games.sort_by_key(|g| g.name.to_lowercase());
        let cards: Vec<CardView> = games
            .into_iter()
            .map(|g| {
                let mut subtitle = g.kind_label().to_string();
                if g.playtime_secs >= 60 {
                    subtitle.push_str(&format!(" · {}", fmt_duration(g.playtime_secs)));
                }
                CardView {
                    id: g.id.clone(),
                    name: g.name.clone(),
                    subtitle,
                    art: g.art.clone().filter(|a| a.exists()),
                    running: self.running.contains_key(&g.id),
                    missing: g.is_missing(),
                }
            })
            .collect();

        if cards.is_empty() {
            ui.add_space(20.0);
            ui.vertical_centered(|ui| ui.label("No games match your search."));
            return;
        }

        let mut action = None;
        egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                ui.add_space(8.0);
                let gap = 18.0;
                let cols =
                    (((ui.available_width() + gap) / (CARD_W + gap)).floor() as usize).max(1);
                for row in cards.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for card in row {
                            if let Some(a) = game_card(ui, card) {
                                action = Some(a);
                            }
                        }
                    });
                    ui.add_space(gap);
                }
            });
        if let Some(action) = action {
            self.card_action(action);
        }
    }

    fn card_action(&mut self, action: CardAction) {
        match action {
            CardAction::Play(id) => self.play(&id),
            CardAction::Props(id) => {
                if let Some(g) = self.lib.get(&id) {
                    self.props = Some(PropsDialog {
                        id: g.id.clone(),
                        name: g.name.clone(),
                        args: g.args.clone(),
                        runner: g.runner.clone(),
                        error: None,
                    });
                }
            }
            CardAction::OpenFolder(id) => {
                if let Some(g) = self.lib.get(&id) {
                    match (&g.kind, g.folder()) {
                        (_, Some(dir)) => launch::open_path(dir),
                        (GameKind::Steam { appid }, None) => {
                            let mut cmd = launch::steam_uri_command(&format!(
                                "steam://nav/games/details/{appid}"
                            ));
                            if let Ok(mut c) =
                                cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn()
                            {
                                std::thread::spawn(move || c.wait());
                            }
                        }
                        _ => {}
                    }
                }
            }
            CardAction::ChooseArt(id) => self.pick_file(Pick::Art(id), "Choose cover art", true),
            CardAction::RefreshArt(id) => {
                if let Some(g) = self.lib.get_mut(&id) {
                    g.art_checked = false;
                }
                self.queue_art(&id);
                self.set_status("Looking for new art…", false);
            }
            CardAction::Remove(id) => {
                let name = self
                    .lib
                    .get(&id)
                    .map(|g| g.name.clone())
                    .unwrap_or_default();
                self.lib.remove(&id);
                self.dirty = true;
                self.set_status(
                    format!("Removed {name} from your library (its files are untouched). Settings → Forget removed games brings it back on the next scan."),
                    false,
                );
            }
        }
    }

    fn updates_tab(&mut self, ui: &mut egui::Ui) {
        for flavor in Flavor::ALL {
            let state = self.releases.entry(flavor).or_default();
            if state.latest.is_none() && !state.checking {
                self.check_release(flavor);
            }
        }
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(760.0);
            ui.add_space(8.0);

            self.app_update_section(ui);

            // Proton Experimental
            section(ui, "Proton Experimental", |ui| {
                ui.label("Valve's newest Proton, and the default for Windows games when it's installed. It's distributed through Steam, which keeps it up to date.");
                ui.add_space(4.0);
                let exp = self.protons.iter().find(|p| p.kind == ProtonKind::Experimental).cloned();
                match (&exp, self.steam_roots.is_empty()) {
                    (Some(p), _) => {
                        ui.label(RichText::new(format!("✔ Installed {}", p.version.as_deref().unwrap_or(""))).color(OK));
                        ui.label(RichText::new(p.dir.display().to_string()).small().weak());
                        if ui.button("Check for updates in Steam").clicked() {
                            self.steam_install_experimental();
                        }
                    }
                    (None, false) => {
                        ui.label(RichText::new("Not installed").color(ERROR));
                        if ui.button("Install through Steam").clicked() {
                            self.steam_install_experimental();
                        }
                    }
                    (None, true) => {
                        ui.label(RichText::new("Steam isn't installed, so Proton Experimental isn't available. Proton-CachyOS and GE-Proton below work without Steam.").color(ERROR));
                    }
                }
            });

            for flavor in Flavor::ALL {
                self.release_section(ui, flavor);
            }

            // Everything installed
            section(ui, "Installed Proton versions", |ui| {
                if self.protons.is_empty() {
                    ui.label("None found yet.");
                }
                let default = self.resolve(&RunnerChoice::Auto).map(|r| r.label());
                let mut remove = None;
                for p in &self.protons {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&p.name).strong());
                        if default.as_deref() == Some(p.name.as_str()) {
                            ui.label(RichText::new("default").small().color(ACCENT));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if p.removable {
                                if self.confirm_remove_proton.as_deref() == Some(p.name.as_str()) {
                                    if ui.button(RichText::new("Yes, delete it").color(ERROR)).clicked() {
                                        remove = Some(p.clone());
                                    }
                                    if ui.button("Cancel").clicked() {
                                        self.confirm_remove_proton = None;
                                    }
                                } else if ui.button("Remove").clicked() {
                                    self.confirm_remove_proton = Some(p.name.clone());
                                }
                            } else {
                                ui.label(RichText::new(if p.dir.starts_with("/usr") { "system" } else { "Steam" }).small().weak());
                            }
                        });
                    });
                }
                if let Some(p) = remove {
                    self.confirm_remove_proton = None;
                    self.spawn(move || {
                        Msg::ProtonRemoved(std::fs::remove_dir_all(&p.dir).map(|_| p.name.clone()).map_err(|e| e.to_string()))
                    });
                }
            });

            // System packages
            section(ui, "System software", |ui| {
                ui.label(format!("Detected: {}", self.distro.name));
                ui.add_space(4.0);
                egui::Grid::new("deps").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
                    for d in &self.deps {
                        if d.present {
                            ui.label(RichText::new("✔").color(OK));
                        } else {
                            ui.label(RichText::new("✘").color(ERROR));
                        }
                        ui.label(RichText::new(d.name).strong());
                        ui.label(RichText::new(d.why).weak());
                        ui.end_row();
                    }
                });
                ui.add_space(6.0);
                let missing: Vec<&'static str> = match self.distro.pm {
                    Some(pm) => self
                        .deps
                        .iter()
                        .filter(|d| !d.present)
                        .filter_map(|d| deps::package_for(pm, d.command))
                        .collect(),
                    None => Vec::new(),
                };
                ui.horizontal(|ui| {
                    if self.deps_busy {
                        ui.spinner();
                        ui.label("Installing… (enter your password in the prompt)");
                    } else if !missing.is_empty() {
                        if ui.button(format!("Install missing: {}", missing.join(", "))).clicked() {
                            self.install_deps(missing.clone());
                        }
                    } else if self.distro.pm.is_none() && self.deps.iter().any(|d| !d.present) {
                        ui.label("Install the missing ones with your distro's package manager.");
                    } else {
                        ui.label(RichText::new("Everything available for your distro is installed.").color(OK));
                    }
                    if ui.button("⟳ Re-check").clicked() {
                        self.refresh_tools();
                    }
                });
            });
        });
    }

    /// One downloadable Proton in the Updates tab: latest release, install button, progress.
    fn release_section(&mut self, ui: &mut egui::Ui, flavor: Flavor) {
        let installed_names: Vec<String> = self.protons.iter().map(|p| p.name.clone()).collect();
        let umu = self.env.umu.is_some();
        let mut install = None;
        let mut recheck = false;
        let state = self.releases.entry(flavor).or_default();
        section(ui, flavor.label(), |ui| {
            ui.label(match flavor {
                Flavor::CachyOs => "Valve's Proton Experimental, built by CachyOS with extra fixes and speedups. The default when Steam's own Proton Experimental isn't installed. Downloads straight from its GitHub releases.",
                Flavor::Ge => "A community Proton build with extra fixes for games outside Steam. Downloads straight from its GitHub releases.",
            });
            if flavor == Flavor::CachyOs && !umu {
                ui.label(RichText::new("Needs umu-launcher to run outside Steam (see System software below). Until then, GE-Proton is used by default.").color(ERROR));
            }
            ui.add_space(4.0);
            match &state.latest {
                _ if state.checking => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Checking for the latest release…");
                    });
                }
                Some(Ok(rel)) => {
                    let have = rel.is_installed(&installed_names);
                    ui.horizontal(|ui| {
                        ui.label(format!("Latest: {}", rel.tag));
                        if have {
                            ui.label(RichText::new("✔ installed").color(OK));
                        }
                    });
                    if let Some((done, total)) = state.progress {
                        let frac = if total > 0 {
                            done as f32 / total as f32
                        } else {
                            0.0
                        };
                        ui.add(egui::ProgressBar::new(frac).text(format!(
                            "Downloading {} / {} MB",
                            done / 1_048_576,
                            total / 1_048_576
                        )));
                    } else if !have {
                        let label = format!(
                            "Download and install {} ({} MB)",
                            rel.tag,
                            rel.size / 1_048_576
                        );
                        if ui.button(label).clicked() {
                            install = Some(rel.clone());
                        }
                    }
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(format!("Couldn't reach GitHub: {e}")).color(ERROR));
                }
                None => {}
            }
            if ui
                .add_enabled(
                    !state.checking && state.progress.is_none(),
                    egui::Button::new("⟳ Check again"),
                )
                .clicked()
            {
                recheck = true;
            }
        });
        if let Some(rel) = install {
            self.install_release(rel);
        }
        if recheck {
            self.check_release(flavor);
        }
    }

    /// The launcher's own version and updates, at the top of the Updates tab.
    fn app_update_section(&mut self, ui: &mut egui::Ui) {
        let mut check = false;
        let mut install = None;
        let mut restart = false;
        let can_restart = self.running.is_empty();
        let mut auto = self.lib.settings.auto_update;
        let u = &self.update;
        section(ui, "SimpleGamesLinux", |ui| {
            ui.label(format!("This is version {}.", env!("CARGO_PKG_VERSION")));
            ui.add_space(4.0);
            if let Some(tag) = &u.installed {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("✔ {tag} is installed.")).color(OK));
                    if ui
                        .add_enabled(
                            can_restart,
                            egui::Button::new(RichText::new("⟳ Restart now").strong()),
                        )
                        .on_disabled_hover_text("Close your running games first")
                        .clicked()
                    {
                        restart = true;
                    }
                });
            } else if u.checking {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking for a new version…");
                });
            } else if let Some((done, total)) = u.progress {
                let frac = if total > 0 {
                    done as f32 / total as f32
                } else {
                    0.0
                };
                ui.add(egui::ProgressBar::new(frac).text(format!(
                    "Downloading the update: {:.1} / {:.1} MB",
                    done as f64 / 1_048_576.0,
                    total as f64 / 1_048_576.0
                )));
            } else {
                match &u.latest {
                    Some(Ok(rel)) if rel.is_newer() => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("{} is available.", rel.tag)).strong());
                            ui.hyperlink_to("What's new", &rel.page);
                        });
                        match u.kind.why_not() {
                            None => {
                                if ui
                                    .button(
                                        RichText::new(format!("Update to {}", rel.tag)).strong(),
                                    )
                                    .clicked()
                                {
                                    install = Some(rel.clone());
                                }
                            }
                            Some(why) => {
                                ui.label(RichText::new(why).weak());
                            }
                        }
                    }
                    Some(Ok(_)) => {
                        ui.label(RichText::new("✔ You have the newest version.").color(OK));
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(format!("Couldn't reach GitHub: {e}")).color(ERROR));
                    }
                    None => {}
                }
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !u.checking && u.progress.is_none(),
                        egui::Button::new("⟳ Check for updates"),
                    )
                    .clicked()
                {
                    check = true;
                }
                if u.kind.why_not().is_none() {
                    ui.checkbox(&mut auto, "Update automatically when the launcher starts");
                }
            });
        });
        if auto != self.lib.settings.auto_update {
            self.lib.settings.auto_update = auto;
            self.dirty = true;
        }
        if check {
            self.check_app_update(false);
        }
        if let Some(rel) = install {
            self.install_app_update(rel);
        }
        if restart {
            self.restart();
        }
    }

    fn check_app_update(&mut self, auto: bool) {
        if self.update.checking || self.update.progress.is_some() {
            return;
        }
        self.update.checking = true;
        self.spawn(move || Msg::AppLatest(selfupdate::fetch_latest(), auto));
    }

    fn install_app_update(&mut self, rel: AppRelease) {
        let (InstallKind::Home(exe), None) = (&self.update.kind, &self.update.progress) else {
            return;
        };
        let exe = exe.clone();
        self.update.progress = Some((0, rel.size));
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.spawn(move || {
            let last = Cell::new(u64::MAX);
            let result = selfupdate::install(&rel, &exe, |done, total| {
                let pct = (done * 100).checked_div(total).unwrap_or(0);
                if pct != last.get() {
                    last.set(pct);
                    let _ = tx.send(Msg::AppProgress(done, total));
                    ctx.request_repaint();
                }
            });
            Msg::AppUpdated(result.map(|()| rel.tag.clone()))
        });
    }

    /// Starts the (updated) launcher again and closes this one. Games started from here
    /// keep running either way.
    fn restart(&mut self) {
        if self.dirty {
            self.save();
        }
        let Some(exe) = self.update.exe.clone() else {
            return;
        };
        match std::process::Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(_) => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.set_status(
                format!("Couldn't restart: {e}. Close and reopen the launcher."),
                true,
            ),
        }
    }

    fn check_release(&mut self, flavor: Flavor) {
        self.releases.entry(flavor).or_default().checking = true;
        self.spawn(move || Msg::Latest(flavor, proton::fetch_latest(flavor)));
    }

    fn install_release(&mut self, rel: proton::Release) {
        let flavor = rel.flavor;
        let state = self.releases.entry(flavor).or_default();
        if state.progress.is_some() {
            return;
        }
        state.progress = Some((0, rel.size));
        let dest = proton::install_dir(&self.steam_roots, &self.paths.tools);
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.spawn(move || {
            let last = Cell::new(u64::MAX);
            let result = proton::install(&rel, &dest, |done, total| {
                let pct = (done * 100).checked_div(total).unwrap_or(0);
                if pct != last.get() {
                    last.set(pct);
                    let _ = tx.send(Msg::Progress(flavor, done, total));
                    ctx.request_repaint();
                }
            });
            Msg::Installed(flavor, result)
        });
    }

    fn steam_install_experimental(&mut self) {
        let mut cmd = launch::steam_uri_command(&format!(
            "steam://install/{}",
            proton::PROTON_EXPERIMENTAL_APPID
        ));
        match cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
            Ok(mut c) => {
                std::thread::spawn(move || c.wait());
                self.set_status("Asked Steam to install/update Proton Experimental. Press ⟳ Re-check when it's done.", false);
            }
            Err(e) => self.set_status(format!("Couldn't open Steam: {e}"), true),
        }
    }

    fn install_deps(&mut self, packages: Vec<&'static str>) {
        let Some(pm) = self.distro.pm else { return };
        match deps::install_command(pm, &packages) {
            Ok(mut cmd) => {
                self.deps_busy = true;
                self.spawn(move || {
                    let result = match cmd.output() {
                        Ok(out) if out.status.success() => Ok(()),
                        Ok(out) if matches!(out.status.code(), Some(126) | Some(127)) => {
                            Err("Install cancelled (no password entered).".to_string())
                        }
                        Ok(out) => {
                            let text = String::from_utf8_lossy(&out.stdout).to_string()
                                + &String::from_utf8_lossy(&out.stderr);
                            let last = text
                                .lines()
                                .rev()
                                .find(|l| !l.trim().is_empty())
                                .unwrap_or("unknown error");
                            Err(format!("Some packages didn't install: {last}"))
                        }
                        Err(e) => Err(format!("Couldn't run the installer: {e}")),
                    };
                    Msg::DepsDone(result)
                });
            }
            Err(e) => self.set_status(e, true),
        }
    }

    fn settings_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            ui.set_max_width(760.0);
            ui.add_space(8.0);
            section(ui, "Windows games", |ui| {
                ui.label("Default compatibility tool (each game can override this in Properties):");
                let auto_label = format!(
                    "Automatic (now: {})",
                    proton::resolve(&RunnerChoice::Auto, &RunnerChoice::Auto, &self.protons, self.wine_available(), self.env.umu.is_some())
                        .map(|r| r.label())
                        .unwrap_or_else(|| "nothing installed".into())
                );
                let mut choice = self.lib.settings.default_runner.clone();
                runner_combo(ui, "default-runner", &mut choice, &self.protons, &auto_label);
                if choice != self.lib.settings.default_runner {
                    self.lib.settings.default_runner = choice;
                    self.dirty = true;
                }
                ui.label(RichText::new("Automatic uses Proton Experimental if Steam has it, otherwise the newest GE-Proton, otherwise Wine.").small().weak());
                if self.env.umu.is_some() {
                    ui.label(RichText::new("umu-launcher found: Proton runs inside Steam's runtime, like it does in Steam.").small().color(OK));
                }
            });

            section(ui, "Finding games", |ui| {
                let s = &mut self.lib.settings;
                self.dirty |= ui.checkbox(&mut s.scan_on_start, "Scan for new games when the launcher starts").changed();
                self.dirty |= ui
                    .checkbox(&mut s.watch_downloads, "Watch Downloads and the folders in it for installers and games (asks once per file)")
                    .changed();
                self.dirty |= ui
                    .checkbox(&mut s.online_art, "Look up cover art online (Steam store), by game name")
                    .changed();
                ui.add_space(6.0);
                ui.label(RichText::new("Always scanned:").strong());
                for p in ["~/Games", "~/GOG Games", "~/.wine", "Bottles prefixes", "Steam libraries", "~/Downloads (and its folders)"] {
                    ui.label(RichText::new(format!("  {p}")).weak());
                }
                ui.add_space(4.0);
                ui.label(RichText::new("Your extra folders (each subfolder is treated as a game):").strong());
                let mut remove = None;
                for (i, dir) in self.lib.settings.extra_scan_dirs.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(dir.display().to_string());
                        if ui.small_button("✖").on_hover_text("Stop scanning this folder").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    self.lib.settings.extra_scan_dirs.remove(i);
                    self.dirty = true;
                }
                if ui.button("➕ Add folder…").clicked() {
                    self.pick_file(Pick::ScanFolder, "Choose a folder with games in it", false);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let n = self.lib.ignored.len();
                    if ui.add_enabled(n > 0, egui::Button::new(format!("Forget removed games ({n})"))).clicked() {
                        self.lib.ignored.clear();
                        self.dirty = true;
                        self.start_scan();
                    }
                    let n = self.lib.asked_downloads.len();
                    if ui.add_enabled(n > 0, egui::Button::new(format!("Ask again about Downloads files ({n})"))).clicked() {
                        self.lib.asked_downloads.clear();
                        self.dirty = true;
                        self.check_downloads();
                    }
                });
            });

            section(ui, "Where things are kept", |ui| {
                for (label, path) in [
                    ("Library and settings", self.paths.data.clone()),
                    ("Windows prefixes (one per game)", self.paths.prefixes.clone()),
                    ("Game logs", self.paths.logs.clone()),
                    ("Cover art", self.paths.art.clone()),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(label);
                        if ui.link(path.display().to_string()).clicked() {
                            launch::open_path(&path);
                        }
                    });
                }
                ui.add_space(4.0);
                ui.label(RichText::new(format!("SimpleGamesLinux {}", env!("CARGO_PKG_VERSION"))).small().weak());
            });
        });
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if self.add.is_some() {
            self.add_dialog(ctx);
        } else if self.props.is_some() {
            self.props_dialog(ctx);
        } else if self.save_prompt.is_some() {
            self.save_dialog(ctx);
        } else if !self.prompts.is_empty() && self.installing.is_empty() {
            // Wait until installers finish before asking about anything new.
            self.download_prompt(ctx);
        }
    }

    fn download_prompt(&mut self, ctx: &egui::Context) {
        let Some(f) = self.prompts.front().cloned() else {
            return;
        };
        let runner = self.resolve(&RunnerChoice::Auto).map(|r| r.label());
        let pending = self.prompts.len();
        let downloads = self.paths.downloads();
        let mut answer = None;
        let mut skip_all = false;
        egui::Modal::new(egui::Id::unique("download-prompt")).show(ctx, |ui| {
            ui.set_width(440.0);
            let title = if f.is_installer { "New installer in Downloads" } else { "New game in Downloads" };
            ui.label(RichText::new(title).size(18.0).strong());
            ui.add_space(6.0);
            ui.label(RichText::new(&f.name).strong().color(ACCENT));
            // Where it is inside Downloads, e.g. "games/Cool Game/CoolGame.exe".
            let shown = f.path.strip_prefix(&downloads).unwrap_or(&f.path);
            ui.add(egui::Label::new(RichText::new(shown.display().to_string()).weak()).truncate());
            ui.add_space(6.0);
            if f.is_installer {
                ui.label(format!(
                    "Install it? It runs with {} in its own Windows prefix, and the game is added to your library when it's done.",
                    runner.as_deref().unwrap_or("Proton/Wine")
                ));
            } else {
                ui.label(match f.ty {
                    ExeType::Windows => "Add it to your library as a Windows game?",
                    ExeType::Native => "Add it to your library as a Linux game?",
                });
            }
            ui.add_space(4.0);
            ui.label(RichText::new("You won't be asked about this file again.").small().weak());
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let yes = if f.is_installer { "Install" } else { "Add to library" };
                if ui.button(RichText::new(yes).strong()).clicked() {
                    answer = Some(true);
                }
                if ui.button("Skip").clicked() {
                    answer = Some(false);
                }
                if pending > 1 && ui.button(format!("Skip all {pending}")).clicked() {
                    skip_all = true;
                }
            });
        });
        if skip_all {
            for f in self.prompts.drain(..) {
                self.lib.asked_downloads.insert(f.path);
            }
            self.dirty = true;
        } else if let Some(a) = answer {
            self.answer_prompt(a);
        }
    }

    fn add_dialog(&mut self, ctx: &egui::Context) {
        let mut close = false;
        let mut browse = false;
        let mut submit = false;
        let add = self.add.as_mut().unwrap();
        egui::Modal::new(egui::Id::unique("add-game")).show(ctx, |ui| {
            ui.set_width(480.0);
            ui.label(RichText::new("Add a game").size(18.0).strong());
            ui.label("Pick a Windows .exe, or a Linux program (binary, AppImage or .sh).");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut add.path)
                        .hint_text("/path/to/game.exe")
                        .desired_width(370.0),
                );
                browse = ui.button("Browse…").clicked();
            });
            ui.add(
                egui::TextEdit::singleline(&mut add.name)
                    .hint_text("Name (optional)")
                    .desired_width(460.0),
            );
            if let Some(e) = &add.error {
                ui.label(RichText::new(e).color(ERROR));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                submit = ui.button(RichText::new("Add").strong()).clicked();
                close = ui.button("Cancel").clicked();
            });
        });
        if browse {
            self.pick_file(Pick::AddGame, "Choose a game", false);
        }
        if close {
            self.add = None;
        } else if submit {
            self.submit_add();
        }
    }

    fn submit_add(&mut self) {
        let Some(add) = &mut self.add else { return };
        let raw = add.path.trim().trim_matches(['"', '\'']);
        let path = PathBuf::from(raw.strip_prefix("file://").unwrap_or(raw));
        let path = if let Some(rest) = path.to_str().and_then(|s| s.strip_prefix("~/")) {
            self.paths.home.join(rest)
        } else {
            path
        };
        if raw.is_empty() {
            add.error = Some("Pick a file first (Browse…), or paste its path.".into());
            return;
        }
        let Some(ty) = scan::detect_file(&path) else {
            add.error = Some(if path.exists() {
                "That isn't a Windows .exe or a Linux program.".into()
            } else {
                "There's no file at that path.".into()
            });
            return;
        };
        let name = if add.name.trim().is_empty() {
            suggest_name(&path)
        } else {
            add.name.trim().to_string()
        };
        let id = id_for_path(&path);
        if self.lib.contains(&id) {
            add.error = Some("That game is already in your library.".into());
            return;
        }
        let kind = match ty {
            ExeType::Windows => GameKind::Windows {
                prefix: self.paths.new_prefix(&id),
                exe: path,
            },
            ExeType::Native => GameKind::Native { exe: path },
        };
        self.lib.ignored.remove(&id);
        self.lib
            .add(Game::new(id.clone(), name.clone(), kind, Source::Manual));
        self.queue_art(&id);
        self.dirty = true;
        self.add = None;
        self.set_status(format!("Added {name}."), false);
    }

    fn props_dialog(&mut self, ctx: &egui::Context) {
        let Some(id) = self.props.as_ref().map(|p| p.id.clone()) else {
            return;
        };
        let Some(game) = self.lib.get(&id).cloned() else {
            self.props = None;
            return;
        };
        let auto_label = format!(
            "Default ({})",
            self.resolve(&RunnerChoice::Auto)
                .map(|r| r.label())
                .unwrap_or_else(|| "nothing installed".into())
        );
        let protons = self.protons.clone();
        let log = self.paths.logs.join(format!("{id}.log"));
        let mut action: Option<&str> = None;
        let props = self.props.as_mut().unwrap();
        egui::Modal::new(egui::Id::unique("props")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new(&game.name).size(18.0).strong());
            ui.label(RichText::new(format!(
                "{} game · played {}",
                game.kind_label(),
                if game.playtime_secs > 0 { fmt_duration(game.playtime_secs) } else { "never".into() }
            )).weak());
            ui.add_space(8.0);
            egui::Grid::new("props-grid").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut props.name).desired_width(380.0));
                ui.end_row();
                if !matches!(game.kind, GameKind::Steam { .. }) {
                    ui.label("Launch options");
                    ui.add(egui::TextEdit::singleline(&mut props.args).hint_text("e.g. -windowed -dx11").desired_width(380.0));
                    ui.end_row();
                }
                if matches!(game.kind, GameKind::Windows { .. }) {
                    ui.label("Run with");
                    runner_combo(ui, "game-runner", &mut props.runner, &protons, &auto_label);
                    ui.end_row();
                }
                if let Some(exe) = game.exe() {
                    ui.label("Program");
                    ui.add(egui::Label::new(RichText::new(exe.display().to_string()).small()).truncate());
                    ui.end_row();
                }
                if let Some(prefix) = game.prefix() {
                    ui.label("Prefix");
                    ui.add(egui::Label::new(RichText::new(prefix.display().to_string()).small()).truncate());
                    ui.end_row();
                }
                if let GameKind::Steam { appid } = game.kind {
                    ui.label("Steam app");
                    ui.label(appid.to_string());
                    ui.end_row();
                }
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if game.folder().is_some() && ui.button("📂 Open folder").clicked() {
                    action = Some("folder");
                }
                if log.exists() && ui.button("📄 Open log").clicked() {
                    action = Some("log");
                }
                if game.prefix().is_some()
                    && ui
                        .button("🧩 Winetricks")
                        .on_hover_text("Install Windows components like DirectX, .NET or Visual C++ into this game's prefix")
                        .clicked()
                {
                    action = Some("winetricks");
                }
                if game.prefix().is_some()
                    && ui
                        .button("💾 Find saves")
                        .on_hover_text("Look for this game's saves in your other Wine and Proton prefixes (Steam, ~/.wine, Bottles, Lutris) and copy them here")
                        .clicked()
                {
                    action = Some("saves");
                }
                if ui.button("🖼 Choose art…").clicked() {
                    action = Some("art");
                }
                if ui.button("⟳ Refresh art").clicked() {
                    action = Some("refresh-art");
                }
            });
            if let Some(e) = &props.error {
                ui.label(RichText::new(e).color(ERROR));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Save").strong()).clicked() {
                    action = Some("save");
                }
                if ui.button("Cancel").clicked() {
                    action = Some("cancel");
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button(RichText::new("Remove from library").color(ERROR)).clicked() {
                        action = Some("remove");
                    }
                });
            });
        });

        match action {
            Some("save") => {
                let p = self.props.take().unwrap();
                if let Some(g) = self.lib.get_mut(&id) {
                    let renamed = g.name != p.name.trim() && !p.name.trim().is_empty();
                    if renamed {
                        g.name = p.name.trim().to_string();
                    }
                    g.args = p.args;
                    g.runner = p.runner;
                    self.dirty = true;
                    // A new name may find better art, unless the user picked their own.
                    if renamed
                        && g.art
                            .as_ref()
                            .is_none_or(|a| !a.to_string_lossy().contains("-custom-"))
                    {
                        self.queue_art(&id);
                    }
                }
            }
            Some("cancel") => self.props = None,
            Some("remove") => {
                self.props = None;
                self.card_action(CardAction::Remove(id));
            }
            Some("folder") => self.card_action(CardAction::OpenFolder(id)),
            Some("log") => launch::open_path(&log),
            Some("art") => self.card_action(CardAction::ChooseArt(id)),
            Some("saves") => match self.find_saves(&id, false) {
                Ok(()) => self.props = None,
                Err(e) => {
                    if let Some(p) = &mut self.props {
                        p.error = Some(e);
                    }
                }
            },
            Some("refresh-art") => self.card_action(CardAction::RefreshArt(id)),
            Some("winetricks") => {
                let runner = self
                    .props
                    .as_ref()
                    .map(|p| p.runner.clone())
                    .unwrap_or_default();
                let result = match (game.prefix(), self.resolve(&runner)) {
                    (Some(prefix), Some(r)) => {
                        launch::winetricks_command(prefix, &r).and_then(|c| {
                            launch::spawn_logged(
                                c,
                                &self.paths.logs.join(format!("{id}-winetricks.log")),
                            )
                        })
                    }
                    _ => Err("No Proton or Wine found. Get one from the Updates tab.".into()),
                };
                match result {
                    Ok(mut child) => {
                        std::thread::spawn(move || child.wait());
                        if let Some(p) = &mut self.props {
                            p.error = None;
                        }
                    }
                    Err(e) => {
                        if let Some(p) = &mut self.props {
                            p.error = Some(e);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.process_messages();
        if self.last_downloads_check.elapsed() > Duration::from_secs(30) {
            self.check_downloads();
        }
        ctx.request_repaint_after(Duration::from_secs(30));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status").show(ui, |ui| {
            ui.add_space(3.0);
            self.status_bar(ui);
            ui.add_space(1.0);
        });
        egui::CentralPanel::default().show(ui, |ui| match self.tab {
            Tab::Library => self.library_tab(ui),
            Tab::Updates => self.updates_tab(ui),
            Tab::Settings => self.settings_tab(ui),
        });
        self.dialogs(&ctx);
        if self.dirty {
            self.save();
        }
    }
}

/// Draws one game tile. Returns what the user clicked, if anything.
fn game_card(ui: &mut egui::Ui, card: &CardView) -> Option<CardAction> {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(CARD_W, CARD_IMG_H + 42.0), Sense::click());
    let img_rect = egui::Rect::from_min_size(rect.min, Vec2::new(CARD_W, CARD_IMG_H));
    let painter = ui.painter_at(rect);
    let hovered = resp.hovered();
    painter.rect_filled(img_rect, 8.0, tile_color(&card.name));

    let mut is_cover = false;
    if let Some(art) = &card.art {
        let image = egui::Image::new(format!("file://{}", art.display())).corner_radius(8);
        if let Ok(poll) = image.load_for_size(ui.ctx(), img_rect.size())
            && let Some(size) = poll.size()
        {
            let aspect = size.x / size.y.max(1.0);
            is_cover = (aspect - 2.0 / 3.0).abs() < 0.08;
            let target = if is_cover {
                img_rect
            } else if size.x <= 300.0 && (aspect - 1.0).abs() < 0.2 {
                // An icon: show it in the upper part with the name under it.
                let side = size.x.clamp(64.0, 112.0);
                egui::Rect::from_center_size(
                    img_rect.center() - Vec2::new(0.0, 30.0),
                    Vec2::splat(side),
                )
            } else {
                // Landscape store header: full width, centered.
                let h = CARD_W / aspect;
                egui::Rect::from_center_size(
                    img_rect.center() - Vec2::new(0.0, 20.0),
                    Vec2::new(CARD_W, h),
                )
            };
            image.paint_at(ui, target);
        }
    } else {
        painter.text(
            img_rect.center() - Vec2::new(0.0, 30.0),
            Align2::CENTER_CENTER,
            initials(&card.name),
            FontId::proportional(44.0),
            Color32::from_white_alpha(200),
        );
    }
    if !is_cover {
        let galley = painter.layout(
            card.name.clone(),
            FontId::proportional(15.0),
            Color32::WHITE,
            CARD_W - 20.0,
        );
        let pos = egui::pos2(
            img_rect.center().x - galley.size().x / 2.0,
            img_rect.bottom() - 70.0,
        );
        painter.galley(pos, galley, Color32::WHITE);
    }

    if card.missing {
        painter.rect_filled(img_rect, 8.0, Color32::from_black_alpha(160));
        painter.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            "Files missing",
            FontId::proportional(16.0),
            ERROR,
        );
    } else if card.running {
        painter.rect_filled(img_rect, 8.0, Color32::from_black_alpha(120));
        painter.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            "▶ Running",
            FontId::proportional(18.0),
            OK,
        );
    } else if hovered {
        painter.rect_filled(img_rect, 8.0, Color32::from_black_alpha(110));
        painter.circle_filled(img_rect.center(), 30.0, ACCENT);
        painter.text(
            img_rect.center() + Vec2::new(3.0, 0.0),
            Align2::CENTER_CENTER,
            "▶",
            FontId::proportional(28.0),
            Color32::BLACK,
        );
    }
    if hovered {
        painter.rect_stroke(
            img_rect,
            8.0,
            egui::Stroke::new(2.0, ACCENT),
            egui::StrokeKind::Outside,
        );
    }

    let text_rect =
        egui::Rect::from_min_max(egui::pos2(rect.left(), img_rect.bottom() + 4.0), rect.max);
    // A detached child UI: draws inside the card without moving the row's cursor.
    let mut text_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    text_ui.spacing_mut().item_spacing.y = 0.0;
    text_ui.add(
        egui::Label::new(RichText::new(&card.name).strong())
            .truncate()
            .selectable(false),
    );
    text_ui.add(
        egui::Label::new(RichText::new(&card.subtitle).small().weak())
            .truncate()
            .selectable(false),
    );

    let mut action = None;
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        action = Some(CardAction::Play(card.id.clone()));
    }
    resp.context_menu(|ui| {
        let id = || card.id.clone();
        if ui.button("▶ Play").clicked() {
            action = Some(CardAction::Play(id()));
        }
        if ui.button("⚙ Properties…").clicked() {
            action = Some(CardAction::Props(id()));
        }
        if ui.button("📂 Open folder").clicked() {
            action = Some(CardAction::OpenFolder(id()));
        }
        ui.separator();
        if ui.button("🖼 Choose cover art…").clicked() {
            action = Some(CardAction::ChooseArt(id()));
        }
        if ui.button("⟳ Refresh cover art").clicked() {
            action = Some(CardAction::RefreshArt(id()));
        }
        ui.separator();
        if ui
            .button(RichText::new("Remove from library").color(ERROR))
            .clicked()
        {
            action = Some(CardAction::Remove(id()));
        }
    });
    action
}

fn runner_combo(
    ui: &mut egui::Ui,
    id: &str,
    choice: &mut RunnerChoice,
    protons: &[ProtonInstall],
    auto_label: &str,
) {
    let selected = match choice {
        RunnerChoice::Auto => auto_label.to_string(),
        RunnerChoice::Proton(name) if protons.iter().any(|p| &p.name == name) => name.clone(),
        RunnerChoice::Proton(name) => format!("{name} (not installed)"),
        RunnerChoice::Wine => "System Wine".into(),
    };
    egui::ComboBox::from_id_salt(id)
        .selected_text(selected)
        .width(300.0)
        .show_ui(ui, |ui| {
            ui.selectable_value(choice, RunnerChoice::Auto, auto_label);
            for p in protons {
                ui.selectable_value(choice, RunnerChoice::Proton(p.name.clone()), &p.name);
            }
            ui.selectable_value(choice, RunnerChoice::Wine, "System Wine");
        });
}

fn section(ui: &mut egui::Ui, title: &str, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style())
        .inner_margin(12.0)
        .corner_radius(8.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(16.0).strong());
            ui.add_space(4.0);
            body(ui);
        });
    ui.add_space(10.0);
}

/// A name for a picked file: the .exe's product name, else its folder, else the file name.
fn suggest_name(path: &Path) -> String {
    if let Some(n) = art::exe_product_name(path) {
        return n;
    }
    const GENERIC: &[&str] = &[
        "downloads",
        "desktop",
        "bin",
        "binaries",
        "win64",
        "win32",
        "x64",
        "x86",
        "game",
        "games",
        "release",
        "build",
        "home",
        "tmp",
    ];
    if let Some(folder) = path.parent().and_then(|p| p.file_name()) {
        let f = folder.to_string_lossy();
        if !GENERIC.contains(&f.to_lowercase().as_str()) && f.len() > 2 && !f.starts_with('.') {
            return f.to_string();
        }
    }
    clean_name(&path.file_name().unwrap_or_default().to_string_lossy())
}

/// The folders directly inside `dir`.
fn top_dirs(dir: &Path) -> HashSet<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default()
}

fn initials(name: &str) -> String {
    let letters: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().find(|c| c.is_alphanumeric()))
        .take(2)
        .collect();
    letters.to_uppercase()
}

fn tile_color(name: &str) -> Color32 {
    let hash = name
        .bytes()
        .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let hue = (hash % 360) as f32 / 360.0;
    egui::ecolor::Hsva::new(hue, 0.45, 0.32, 1.0).into()
}

fn fmt_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} bytes"),
    }
}

/// "2026-03-03" from Unix seconds (UTC; close enough for "last changed").
fn fmt_date(secs: u64) -> String {
    // Howard Hinnant's days-to-civil algorithm.
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year}-{month:02}-{day:02}")
}

fn fmt_duration(secs: u64) -> String {
    let m = secs / 60;
    match (m / 60, m % 60) {
        (0, 0) => "under a minute".into(),
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_helpers() {
        assert_eq!(fmt_duration(30), "under a minute");
        assert_eq!(fmt_duration(3 * 3600 + 20 * 60), "3h 20m");
        assert_eq!(fmt_date(0), "1970-01-01");
        assert_eq!(fmt_date(1_772_496_000), "2026-03-03");
        assert_eq!(fmt_size(3 * 1024 * 1024 + 1), "3.0 MB");
        assert_eq!(initials("Hollow Knight"), "HK");
        assert_eq!(initials("celeste"), "C");
        assert_eq!(
            suggest_name(Path::new("/home/joe/Downloads/HollowKnight.exe")),
            "Hollow Knight"
        );
        assert_eq!(
            suggest_name(Path::new("/games/Celeste/Celeste.exe")),
            "Celeste"
        );
    }
}

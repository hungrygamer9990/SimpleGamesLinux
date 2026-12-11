//! The window: Library, Updates and Settings tabs.

use crate::art;
use crate::deps;
use crate::launch::{self, LaunchEnv};
use crate::model::*;
use crate::mods::{self, LoaderRelease, ModInfo, ModTarget, Moddable, Platform, SkyrimPlugin};
use crate::paths::Paths;
use crate::procs;
use crate::proton::{self, Flavor, ProtonInstall, ProtonKind, Resolved};
use crate::saves::{self, SaveCandidate};
use crate::scan::{self, DownloadFind, ExeType};
use crate::selfupdate::{self, AppRelease, InstallKind};
use crate::steam;
use crate::theme::{self, ACCENT, ERROR, OK};
use crate::wldnd;
use eframe::egui::{self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, RichText, Sense, Stroke, StrokeKind, Vec2};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const CARD_W: f32 = 166.0;
const CARD_IMG_H: f32 = 246.0;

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
    /// A game's processes were stopped (how many were running).
    Stopped(String, usize),
    LoaderLatest(String, Result<LoaderRelease, String>),
    LoaderProgress(u64, u64),
    LoaderInstalled(Result<String, String>),
    PickedLoaderArchive(Option<PathBuf>),
    /// Mod files picked with Browse… (several at once).
    PickedMods(Vec<PathBuf>),
    /// Each dropped/picked file and the mods it added (or why it didn't).
    ModsAdded(Vec<(String, Result<Vec<String>, String>)>),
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
    /// Only shown when a game with mod support is in the library.
    Mods,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModSubTab {
    Mods,
    Plugins,
}

/// The Mods tab, showing one game's mods.
struct ModsDialog {
    id: String,
    target: ModTarget,
    game_version: Option<String>,
    loader_version: Option<String>,
    mods: Vec<ModInfo>,
    plugins: Vec<SkyrimPlugin>,
    /// What the last add did, per file: (file name, message, is error).
    results: Vec<(String, String, bool)>,
    adding: bool,
    confirm_remove: Option<PathBuf>,
    mod_search: String,
    subtab: ModSubTab,
}

/// Mod loader (SMAPI / SKSE) latest releases and download progress.
#[derive(Default)]
struct LoaderState {
    latest: HashMap<String, Result<LoaderRelease, String>>,
    checking: HashSet<String>,
    progress: Option<(u64, u64)>,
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
    Stop(String),
    Mods(String),
}

/// Snapshot of what a card needs, so drawing doesn't borrow the library.
struct CardView {
    id: String,
    name: String,
    subtitle: String,
    art: Option<PathBuf>,
    running: bool,
    stopping: bool,
    missing: bool,
    /// Shows "Mods…" in the right-click menu.
    moddable: bool,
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
    /// What's running on the system (installers, busy prefixes, Steam games), refreshed
    /// every few seconds.
    activity: procs::Activity,
    last_activity_check: Instant,
    /// Process group of each game we started, for Stop.
    pgids: HashMap<String, u32>,
    stopping: HashSet<String>,
    /// Which games have mod support, worked out once per game (it looks at files).
    moddable: HashMap<String, Option<ModTarget>>,
    mods: Option<ModsDialog>,
    loader: LoaderState,
    /// Drag and drop under Wayland, which winit doesn't deliver (see wldnd.rs).
    wl_dnd: Option<Receiver<wldnd::DndEvent>>,
    /// Tells the Wayland listener whether a drop would land anywhere (the Mods tab).
    wl_accepting: Arc<AtomicBool>,
    wl_hover: bool,
    wl_dropped: Vec<PathBuf>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        egui_extras::install_image_loaders(&ctx);
        theme::apply(&ctx);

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
            activity: procs::snapshot(),
            last_activity_check: Instant::now(),
            pgids: HashMap::new(),
            stopping: HashSet::new(),
            moddable: HashMap::new(),
            mods: None,
            loader: LoaderState::default(),
            wl_dnd: None,
            wl_accepting: Arc::new(AtomicBool::new(false)),
            wl_hover: false,
            wl_dropped: Vec::new(),
        };
        app.listen_for_wayland_drops(cc);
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
            watch_processes: true,
        };
        self.spawn(move || Msg::Scanned(scan::scan(&cfg)));
    }

    fn on_scanned(&mut self, out: scan::ScanOutput) {
        self.scanning = false;
        self.moddable.clear();
        let waited_for = out.installer_running.clone();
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
        let mut msg = match added.len() {
            0 => "Scan finished. No new games found.".to_string(),
            1 => "Scan finished. Found 1 new game.".to_string(),
            n => format!("Scan finished. Found {n} new games."),
        };
        if let Some(installer) = waited_for {
            msg.push_str(&format!(
                " ({installer} is still running, so its prefix and Downloads were left alone; scan again once it's done.)"
            ));
        }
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
        self.refresh_activity();
        // Paused while any installer runs (ours, or one started some other way): it may
        // be unpacking files into Downloads.
        if !self.lib.settings.watch_downloads
            || !self.installing.is_empty()
            || self.activity.installing()
        {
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

    /// Under Wayland, take file drops ourselves (winit doesn't deliver them there).
    fn listen_for_wayland_drops(&mut self, cc: &eframe::CreationContext<'_>) {
        use raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
        let Ok(handle) = cc.display_handle() else {
            return;
        };
        let RawDisplayHandle::Wayland(wayland) = handle.as_raw() else {
            return;
        };
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        // Safety: this is the window's own wl_display, alive as long as the app runs.
        unsafe {
            wldnd::spawn(
                wayland.display.as_ptr(),
                self.wl_accepting.clone(),
                tx,
                move || ctx.request_repaint(),
            );
        }
        self.wl_dnd = Some(rx);
    }

    fn wayland_drops(&mut self) {
        let Some(rx) = &self.wl_dnd else { return };
        while let Ok(e) = rx.try_recv() {
            match e {
                wldnd::DndEvent::Hover(on) => self.wl_hover = on,
                wldnd::DndEvent::Dropped(paths) => self.wl_dropped.extend(paths),
            }
        }
        let on_mods = self.tab == Tab::Mods && self.mods.is_some();
        self.wl_accepting.store(on_mods, Ordering::Relaxed);
        if !on_mods {
            // A drop that raced a tab switch: don't add it later by surprise.
            self.wl_dropped.clear();
        }
    }

    fn refresh_activity(&mut self) {
        self.activity = procs::snapshot();
        self.last_activity_check = Instant::now();
    }

    /// The mod support a game has, if any (worked out once, then remembered).
    fn mod_target(&mut self, id: &str) -> Option<ModTarget> {
        if let Some(t) = self.moddable.get(id) {
            return t.clone();
        }
        let t = self
            .lib
            .get(id)
            .and_then(|g| mods::detect(g, &self.steam_roots));
        self.moddable.insert(id.to_string(), t.clone());
        t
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
        // With SMAPI installed, start it instead of the game (it starts the game).
        let target = self.mod_target(id);
        let modded = match &target {
            Some(t) if game.mods_off => t.plain_exe(),
            Some(t) => t.modded_exe(),
            None => None,
        };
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
            GameKind::Native { exe } => Ok(launch::native_command(
                modded.as_deref().unwrap_or(exe),
                &args,
            )),
            GameKind::Windows { exe, prefix } => match self.resolve(&game.runner) {
                Some(runner) => launch::windows_command(
                    &self.env,
                    modded.as_deref().unwrap_or(exe),
                    &args,
                    prefix,
                    &runner,
                    id,
                ),
                None => Err("No Proton or Wine found. Get one from the Updates tab.".to_string()),
            },
        };
        let log = self.paths.logs.join(format!("{id}.log"));
        // Its own process group, so Stop can end everything it starts.
        let cmd = cmd.map(|mut c| {
            use std::os::unix::process::CommandExt;
            c.process_group(0);
            c
        });
        match cmd.and_then(|cmd| launch::spawn_logged(cmd, &log)) {
            Ok(mut child) => {
                self.running.insert(id.to_string(), Instant::now());
                self.pgids.insert(id.to_string(), child.id());
                self.mark_played(id);
                let with = if modded.is_some() && !game.mods_off {
                    format!(
                        " with {}",
                        target.as_ref().map_or("mods", |t| t.game.loader())
                    )
                } else {
                    String::new()
                };
                self.set_status(format!("Starting {}{with}…", game.name), false);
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
        self.pgids.remove(&id);
        let stopped = self.stopping.remove(&id);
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
        if stopped {
            self.set_status(format!("Stopped {name}."), false);
        } else if code != Some(0) && secs < 15 {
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
                Msg::Stopped(id, n) => {
                    self.refresh_activity();
                    let name = self
                        .lib
                        .get(&id)
                        .map(|g| g.name.clone())
                        .unwrap_or_default();
                    // Games we started also report Exited; Steam games don't, so finish here.
                    if !self.running.contains_key(&id) {
                        self.stopping.remove(&id);
                        if n == 0 {
                            self.set_status(format!("{name} wasn't running."), false);
                        } else {
                            self.set_status(format!("Stopped {name}."), false);
                        }
                    }
                }
                Msg::LoaderLatest(gid, r) => {
                    self.loader.checking.remove(&gid);
                    self.loader.latest.insert(gid, r);
                }
                Msg::LoaderProgress(done, total) => self.loader.progress = Some((done, total)),
                Msg::LoaderInstalled(r) => {
                    self.loader.progress = None;
                    self.refresh_mods();
                    let loader_name = self
                        .mods
                        .as_ref()
                        .map(|d| d.target.game.loader())
                        .unwrap_or("Mod loader");
                    match r {
                        Ok(v) => self.set_status(format!("{loader_name} {v} is installed."), false),
                        Err(e) => {
                            self.set_status(format!("{loader_name} install failed: {e}"), true)
                        }
                    }
                }
                Msg::PickedLoaderArchive(path) => {
                    if let (Some(path), Some(d)) = (path, &self.mods) {
                        let target = d.target.clone();
                        self.spawn(move || {
                            Msg::LoaderInstalled(mods::install_skse_from_archive(&path, &target))
                        });
                    }
                }
                Msg::PickedMods(paths) => self.add_mods(paths),
                Msg::ModsAdded(results) => {
                    if let Some(d) = &mut self.mods {
                        d.adding = false;
                        d.results = results
                            .into_iter()
                            .map(|(file, r)| match r {
                                Ok(names) => (file, format!("Added {}", names.join(", ")), false),
                                Err(e) => (file, e, true),
                            })
                            .collect();
                    }
                    self.refresh_mods();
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
        let ctx = ui.ctx().clone();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

        ui.horizontal(|ui| {
            // Draggable brand area (left).
            let brand_resp = ui
                .horizontal(|ui| {
                    ui.add_space(2.0);
                    ui.add(
                        egui::Image::from_bytes(
                            "bytes://simplegameslinux-header.png",
                            include_bytes!("../assets/simplegameslinux-header.png"),
                        )
                        .fit_to_exact_size(Vec2::splat(36.0)),
                    );
                    ui.add_space(6.0);
                    ui.spacing_mut().item_spacing.x = 0.0;
                    ui.label(
                        RichText::new("SimpleGames")
                            .size(17.0)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.label(RichText::new("Linux").size(17.0).strong().color(ACCENT));
                })
                .response
                .interact(Sense::click_and_drag());
            if brand_resp.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if brand_resp.double_clicked() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
            }

            ui.spacing_mut().item_spacing.x = 6.0;
            ui.add_space(16.0);

            let moddable_count = self.moddable_games().len();
            let mut tabs: Vec<(Tab, &str, Option<String>)> = vec![(Tab::Library, "Library", None)];
            if moddable_count > 0 {
                let badge = (moddable_count > 1).then(|| moddable_count.to_string());
                tabs.push((Tab::Mods, "Mods", badge));
            }
            tabs.extend([
                (Tab::Updates, "Updates", None),
                (Tab::Settings, "Settings", None),
            ]);

            egui::Frame::NONE
                .fill(theme::BG_CANVAS)
                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(255))
                .inner_margin(Margin::same(3))
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (tab, label, badge) in tabs {
                        if theme::nav_pill(ui, label, self.tab == tab, badge.as_deref()).clicked() {
                            if tab == Tab::Mods {
                                let games = self.moddable_games();
                                if games.len() == 1 {
                                    let only_id = games[0].0.clone();
                                    self.open_mods(&only_id);
                                } else {
                                    // Show the moddable games library grid when multiple exist.
                                    self.mods = None;
                                    self.tab = Tab::Mods;
                                }
                            } else {
                                self.tab = tab;
                            }
                        }
                    }
                });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Custom COSMIC client-side window controls on the far right.
                ui.spacing_mut().item_spacing.x = 6.0;
                if theme::window_control_button(ui, theme::WindowBtn::Close, maximized).clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if theme::window_control_button(ui, theme::WindowBtn::Maximize, maximized).clicked()
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                if theme::window_control_button(ui, theme::WindowBtn::Minimize, maximized).clicked()
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }

                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);

                if self.tab == Tab::Library {
                    let scan = ui.add_enabled(!self.scanning, egui::Button::new("⟳ Scan"));
                    if scan
                        .on_hover_text("Look for games in the usual folders, Steam and Downloads")
                        .clicked()
                    {
                        self.start_scan();
                    }
                    if ui.add(theme::primary_button("➕ Add game")).clicked() {
                        self.add = Some(AddDialog {
                            path: String::new(),
                            name: String::new(),
                            error: None,
                        });
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text("🔍 Search library…")
                            .desired_width(180.0),
                    );
                }

                // Remaining empty header area acts as a drag & double-click-to-maximize handle.
                let avail_w = ui.available_width().max(16.0);
                let drag_resp = ui.allocate_response(
                    Vec2::new(avail_w, 30.0),
                    Sense::click_and_drag(),
                );
                if drag_resp.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag_resp.double_clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if self.scanning {
                ui.spinner();
                ui.label(RichText::new("Scanning for games…").color(theme::TEXT_MUTED));
                ui.separator();
            }
            for install in &self.installing {
                ui.spinner();
                ui.label(format!("Installing {}", install.name));
                ui.separator();
            }
            if self.installing.is_empty()
                && let Some(name) = &self.activity.installer
            {
                ui.spinner();
                ui.label(format!("Waiting for {name} to finish"))
                    .on_hover_text("An installer is running, so Downloads prompts and scanning its prefix wait until it's done");
                ui.separator();
            }
            if !self.running.is_empty() {
                let names: Vec<String> = self
                    .running
                    .keys()
                    .filter_map(|id| self.lib.get(id).map(|g| g.name.clone()))
                    .collect();
                theme::badge(ui, &format!("▶ Running: {}", names.join(", ")), OK);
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
                    (_, true) => theme::TEXT_MUTED,
                    _ => theme::TEXT_PRIMARY,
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

        let ids: Vec<String> = self.lib.games.iter().map(|g| g.id.clone()).collect();
        for id in &ids {
            self.mod_target(id);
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
                    running: self.running.contains_key(&g.id)
                        || matches!(g.kind, GameKind::Steam { appid } if self.activity.steam_running.contains(&appid)),
                    stopping: self.stopping.contains(&g.id),
                    missing: g.is_missing(),
                    moddable: self.moddable.get(&g.id).is_some_and(Option::is_some),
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

    /// Ends a game and everything it started, off the UI thread.
    fn stop_game(&mut self, id: &str) {
        let Some(game) = self.lib.get(id).cloned() else {
            return;
        };
        if !self.stopping.insert(id.to_string()) {
            return;
        }
        let pgid = self.pgids.get(id).copied();
        let prefix = game.prefix().map(Path::to_path_buf);
        let wineserver = match self.resolve(&game.runner) {
            Some(Resolved::Proton(p)) => p.wine_bin("wineserver"),
            _ => deps::which("wineserver"),
        };
        let steam_appid = match game.kind {
            GameKind::Steam { appid } => Some(appid),
            _ => None,
        };
        self.set_status(format!("Stopping {}…", game.name), false);
        let id = id.to_string();
        self.spawn(move || {
            let n = procs::stop(&procs::StopTarget {
                pgid,
                prefix: prefix.as_deref(),
                wineserver,
                steam_appid,
            });
            Msg::Stopped(id, n)
        });
    }

    fn card_action(&mut self, action: CardAction) {
        match action {
            CardAction::Play(id) => self.play(&id),
            CardAction::Stop(id) => self.stop_game(&id),
            CardAction::Mods(id) => self.open_mods(&id),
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
        } else if !self.prompts.is_empty()
            && self.installing.is_empty()
            && !self.activity.installing()
        {
            // Wait until installers finish (any installer, not just ours) before asking
            // about anything new, so a prompt never pops up over a setup window.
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

    // ---------- mods ----------

    /// Moddable games in the library, by name.
    fn moddable_games(&mut self) -> Vec<(String, String)> {
        let mut games: Vec<(String, String)> = self
            .lib
            .games
            .iter()
            .map(|g| (g.id.clone(), g.name.clone()))
            .collect();
        games.retain(|(id, _)| self.mod_target(id).is_some());
        games.sort_by_key(|(_, name)| name.to_lowercase());
        games
    }

    /// Keeps the Mods tab valid: leaves it if no moddable game remains, auto-opens
    /// when only one exists, and returns to the Moddable Games Library if the open
    /// game was removed.
    fn check_mods_tab(&mut self) {
        if self.tab != Tab::Mods {
            return;
        }
        let games = self.moddable_games();
        if games.is_empty() {
            self.mods = None;
            self.tab = Tab::Library;
            return;
        }
        let current_ok = self
            .mods
            .as_ref()
            .is_some_and(|d| games.iter().any(|(id, _)| *id == d.id));
        if self.mods.is_some() && !current_ok {
            self.mods = None;
        }
        if self.mods.is_none() && games.len() == 1 {
            let id = games[0].0.clone();
            self.open_mods(&id);
        }
    }

    /// Shows a game's mods in the Mods tab.
    fn open_mods(&mut self, id: &str) {
        let Some(target) = self.mod_target(id) else {
            return;
        };
        self.tab = Tab::Mods;
        let game_version = target.game_version();
        let loader_version = target.loader_version();
        let mods = mods::list_for_target(&target);
        let plugins = mods::list_skyrim_plugins(&target);
        let target_clone = target.clone();
        self.mods = Some(ModsDialog {
            id: id.to_string(),
            target,
            game_version,
            loader_version,
            mods,
            plugins,
            results: Vec::new(),
            adding: false,
            confirm_remove: None,
            mod_search: String::new(),
            subtab: ModSubTab::Mods,
        });
        let gid = id.to_string();
        if !self.loader.latest.contains_key(&gid) && !self.loader.checking.contains(&gid) {
            self.fetch_loader_release(gid, target_clone);
        }
    }

    fn fetch_loader_release(&mut self, gid: String, target: ModTarget) {
        self.loader.checking.insert(gid.clone());
        self.spawn(move || {
            let res = match target.game {
                Moddable::StardewValley => mods::fetch_latest_smapi(),
                Moddable::SkyrimSE | Moddable::SkyrimLE | Moddable::SkyrimVR => {
                    mods::fetch_latest_skse(&target)
                }
            };
            Msg::LoaderLatest(gid, res)
        });
    }

    fn refresh_mods(&mut self) {
        if let Some(d) = &mut self.mods {
            d.game_version = d.target.game_version();
            d.loader_version = d.target.loader_version();
            d.mods = mods::list_for_target(&d.target);
            d.plugins = mods::list_skyrim_plugins(&d.target);
            d.confirm_remove = None;
        }
    }

    fn game_running(&self, id: &str) -> bool {
        self.running.contains_key(id)
            || self.lib.get(id).is_some_and(|g| {
                matches!(g.kind, GameKind::Steam { appid } if self.activity.steam_running.contains(&appid))
            })
    }

    /// Adds dropped or picked files/folders as mods, in the background.
    fn add_mods(&mut self, paths: Vec<PathBuf>) {
        let Some(d) = &mut self.mods else { return };
        if paths.is_empty() || d.adding {
            return;
        }
        d.adding = true;
        d.results.clear();
        let target = d.target.clone();
        self.spawn(move || {
            Msg::ModsAdded(
                paths
                    .iter()
                    .map(|p| {
                        let name = p
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_string();
                        (name, mods::add_for_target(p, &target))
                    })
                    .collect(),
            )
        });
    }

    fn pick_mods(&self, folder: bool) {
        let start = self.paths.downloads();
        self.spawn(move || {
            let dialog = rfd::FileDialog::new().set_directory(start);
            let picked = if folder {
                dialog
                    .set_title("Choose a mod folder")
                    .pick_folder()
                    .map(|p| vec![p])
            } else {
                dialog
                    .set_title("Choose mod .zip or .7z files")
                    .add_filter("Mods", &["zip", "7z"])
                    .pick_files()
            };
            Msg::PickedMods(picked.unwrap_or_default())
        });
    }

    fn pick_loader_archive(&self, loader_name: &str) {
        let start = self.paths.downloads();
        let title = format!("Choose {loader_name} .7z or .zip archive");
        self.spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_directory(start)
                .set_title(title)
                .add_filter("Archives", &["7z", "zip"])
                .pick_file();
            Msg::PickedLoaderArchive(picked)
        });
    }

    fn install_loader(&mut self, rel: LoaderRelease) {
        let Some(d) = &self.mods else { return };
        if self.loader.progress.is_some() {
            return;
        }
        self.loader.progress = Some((0, rel.size));
        let target = d.target.clone();
        let scratch = self.paths.data.join("downloads");
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.spawn(move || {
            let cb = |done, total| {
                let _ = tx.send(Msg::LoaderProgress(done, total));
                ctx.request_repaint();
            };
            let res = match target.game {
                Moddable::StardewValley => mods::install_smapi(&rel, &target, &scratch, cb),
                Moddable::SkyrimSE | Moddable::SkyrimLE | Moddable::SkyrimVR => {
                    mods::install_skse(&rel, &target, &scratch, cb)
                }
            };
            Msg::LoaderInstalled(res)
        });
    }

    /// Grid library of installed moddable games (shown when >1 moddable game exists
    /// and none is currently opened).
    fn mods_library_view(&mut self, ui: &mut egui::Ui) {
        let games = self.moddable_games();
        let mut cards = Vec::with_capacity(games.len());
        for (gid, name) in &games {
            let Some(target) = self.mod_target(gid) else {
                continue;
            };
            let Some(game) = self.lib.get(gid) else {
                continue;
            };
            let art = game.art.clone().filter(|a| a.exists());
            let installed_mods = mods::list_for_target(&target);
            let active_count = installed_mods.iter().filter(|m| m.enabled).count();
            let loader_name = target.game.loader();
            let loader_ver = target.loader_version();
            let plat = match (target.via_steam, target.platform) {
                (true, _) => "Steam",
                (false, Platform::Linux) => "Linux",
                (false, Platform::Windows) => "Windows",
            };
            let status_line = match &loader_ver {
                Some(v) => format!("{loader_name} {v} · {active_count}/{} mods", installed_mods.len()),
                None => format!("{loader_name} not installed · {} mods", installed_mods.len()),
            };
            cards.push((
                gid.clone(),
                name.clone(),
                format!("{} · {plat}", target.game.edition_label()),
                status_line,
                art,
                loader_ver.is_some(),
                self.game_running(gid),
            ));
        }

        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.label(
                RichText::new("Moddable Games Library")
                    .size(20.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.label(
                RichText::new("Only installed games with mod support appear here. Click a game to manage its framework, drag & drop mods, and activation.")
                    .color(theme::TEXT_MUTED),
            );
        });
        ui.add_space(12.0);

        let mut picked: Option<String> = None;
        egui::ScrollArea::vertical()
            .id_salt("mods_library_scroll")
            .auto_shrink(false)
            .show(ui, |ui| {
                let gap = 20.0;
                let cols =
                    (((ui.available_width() + gap) / (CARD_W + gap)).floor() as usize).max(1);
                for row in cards.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for (gid, name, edition_line, status_line, art, loader_ok, running) in row {
                            if mod_library_card(
                                ui,
                                name,
                                edition_line,
                                status_line,
                                art.as_deref(),
                                *loader_ok,
                                *running,
                            )
                            .clicked()
                            {
                                picked = Some(gid.clone());
                            }
                        }
                    });
                    ui.add_space(gap);
                }
            });

        if let Some(gid) = picked {
            self.open_mods(&gid);
        }
    }

    fn mods_tab(&mut self, ui: &mut egui::Ui) {
        if self.mods.is_none() {
            self.mods_library_view(ui);
            return;
        }
        let ctx = ui.ctx().clone();
        let games = self.moddable_games();
        let Some(d) = self.mods.as_ref() else { return };
        let id = d.id.clone();
        let Some(game) = self.lib.get(&id).cloned() else {
            self.mods = None;
            return;
        };
        let running = self.game_running(&id);
        // Files dropped on the window go into Mods (only while this tab is open).
        let mut dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        dropped.append(&mut self.wl_dropped);
        let hovering = self.wl_hover || ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !dropped.is_empty() && !running {
            self.add_mods(dropped);
        }

        let latest = match self.loader.latest.get(&id) {
            Some(Ok(rel)) => Some(rel.clone()),
            _ => None,
        };
        let latest_error = match self.loader.latest.get(&id) {
            Some(Err(e)) => Some(e.clone()),
            _ => None,
        };
        let checking = self.loader.checking.contains(&id);
        let progress = self.loader.progress;

        let switch_options: Vec<(String, String)> = games
            .iter()
            .map(|(gid, gname)| {
                let ed = self
                    .mod_target(gid)
                    .map(|t| t.game.edition_label())
                    .unwrap_or("");
                (gid.clone(), format!("{gname} ({ed})"))
            })
            .collect();

        let d = self.mods.as_ref().unwrap();
        let is_skyrim = d.target.game.is_skyrim();
        let loader = d.target.game.loader();
        let edition = d.target.game.edition_label();
        let mut action: Option<&str> = None;
        let mut switch_to: Option<String> = None;
        let mut back_to_library = false;
        let mut toggle: Option<(ModInfo, bool)> = None;
        let mut remove_mod: Option<ModInfo> = None;
        let mut confirm_remove: Option<PathBuf> = d.confirm_remove.clone();
        let mut plugin_toggle: Option<(String, bool)> = None;
        let mut plugin_move: Option<(String, isize)> = None;
        let mut mods_off = game.mods_off;
        let mut mod_search = d.mod_search.clone();
        let mut subtab = d.subtab;

        // Top click-through breadcrumb + game header (always visible at the top).
        egui::Frame::NONE
            .fill(theme::BG_SURFACE)
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if games.len() > 1 {
                    ui.horizontal(|ui| {
                        if ui.button("← Moddable Games").clicked() {
                            back_to_library = true;
                        }
                        ui.add_space(6.0);
                        ui.label(RichText::new("Switch game:").small().color(theme::TEXT_MUTED));
                        let current_label = format!("{} ({})", game.name, edition);
                        egui::ComboBox::from_id_salt("mods_top_switch_combo")
                            .selected_text(current_label)
                            .width(280.0)
                            .show_ui(ui, |ui| {
                                for (gid, label) in &switch_options {
                                    if ui.selectable_label(*gid == id, label).clicked()
                                        && *gid != id
                                    {
                                        switch_to = Some(gid.clone());
                                    }
                                }
                            });
                    });
                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(8.0);
                }

                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(&game.name)
                                .size(20.0)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            theme::badge(ui, edition, ACCENT);
                            theme::badge(
                                ui,
                                match (d.target.via_steam, d.target.platform) {
                                    (true, _) => "Steam",
                                    (false, Platform::Linux) => "Linux",
                                    (false, Platform::Windows) => "Windows (Proton/Wine)",
                                },
                                theme::TEXT_MUTED,
                            );
                            if let Some(ver) = &d.game_version {
                                theme::badge(ui, &format!("v{ver}"), theme::RUST_WARM);
                            }
                            if let Some(lv) = &d.loader_version {
                                theme::badge(ui, &format!("{loader} {lv}"), OK);
                            }
                        });
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if running {
                            if ui.button(RichText::new("■ Stop").color(ERROR)).clicked() {
                                action = Some("stop");
                            }
                        } else if ui.add(theme::primary_button("▶ Play")).clicked() {
                            action = Some("play");
                        }
                        if ui.button("📂 Mods folder").clicked() {
                            action = Some("folder");
                        }
                        if is_skyrim && ui.button("📂 Data").clicked() {
                            action = Some("data-folder");
                        }
                    });
                });
            });

        ui.add_space(12.0);

        // Left column: Mod Activation Center + Drag & Drop Mods.
        let render_left_controls = |ui: &mut egui::Ui,
                                    action: &mut Option<&str>,
                                    mods_off: &mut bool| {
            theme::section(ui, "Mod Activation Center", |ui| {
                match &d.loader_version {
                    Some(v) => {
                        ui.label(
                            RichText::new(format!("✔ {loader} {v} is installed and ready"))
                                .color(OK)
                                .strong(),
                        );
                    }
                    None => {
                        ui.label(
                            RichText::new(format!(
                                "{loader} isn't installed yet. Install it to activate script mods."
                            ))
                            .color(theme::WARN),
                        );
                    }
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if let Some((done, total)) = progress {
                        let text = if total > 0 {
                            format!("{} / {} MB", done / 1_048_576, total / 1_048_576)
                        } else {
                            format!("{} KB", done >> 10)
                        };
                        ui.add(
                            egui::ProgressBar::new(if total > 0 {
                                done as f32 / total as f32
                            } else {
                                0.4
                            })
                            .desired_width(220.0)
                            .text(text),
                        );
                    } else if checking {
                        ui.spinner();
                        ui.label(RichText::new(format!("Checking {loader}…")).weak());
                    } else {
                        if let Some(rel) = &latest {
                            let newer = d
                                .loader_version
                                .as_deref()
                                .is_none_or(|v| selfupdate::newer(&rel.tag, v));
                            let label = match &d.loader_version {
                                None => format!("Install mod framework ({loader} {})", rel.tag),
                                Some(_) if newer => format!("Update mod framework to {}", rel.tag),
                                Some(_) => "Reinstall mod framework".to_string(),
                            };
                            let resp = if newer {
                                ui.add_enabled(!running, theme::primary_button(label))
                            } else {
                                ui.add_enabled(!running, egui::Button::new(label))
                            };
                            if resp
                                .on_disabled_hover_text("Close the game first")
                                .on_hover_text(if is_skyrim {
                                    "Downloads the matching SKSE build from skse.silverlock.org"
                                } else {
                                    "Downloads SMAPI from GitHub releases (Pathoschild/SMAPI)"
                                })
                                .clicked()
                            {
                                *action = Some("install");
                            }
                        } else if latest_error.is_some() && ui.button("⟳ Retry").clicked() {
                            *action = Some("recheck");
                        }
                        if is_skyrim
                            && ui
                                .add_enabled(!running, egui::Button::new("📦 From .7z/.zip…"))
                                .on_hover_text("Install an SKSE archive you downloaded manually")
                                .clicked()
                        {
                            *action = Some("pick-loader");
                        }
                    }
                });

                if let Some(e) = &latest_error {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Couldn't check for {loader}: {e}"))
                            .small()
                            .color(ERROR),
                    );
                }

                ui.add_space(8.0);
                ui.separator();
                ui.add_space(6.0);

                let count = d.mods.len();
                let active = d.mods.iter().filter(|m| m.enabled).count();
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("{active} of {count} mods active"))
                            .strong()
                            .color(if active > 0 { OK } else { theme::TEXT_MUTED }),
                    );
                    if count > 0 {
                        if ui
                            .add_enabled(!running && active < count, egui::Button::new("Activate all"))
                            .clicked()
                        {
                            *action = Some("enable-all");
                        }
                        if ui
                            .add_enabled(!running && active > 0, egui::Button::new("Deactivate all"))
                            .clicked()
                        {
                            *action = Some("disable-all");
                        }
                    }
                });

                if d.loader_version.is_some() && !d.target.via_steam {
                    ui.add_space(4.0);
                    ui.checkbox(mods_off, "Launch without mod loader (vanilla)");
                }

                if d.loader_version.is_some()
                    && d.target.via_steam
                    && let Some(opts) = d.target.steam_launch_options()
                {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Steam launch options (Steam → {} → Properties):",
                            game.name
                        ))
                        .small()
                        .color(theme::TEXT_MUTED),
                    );
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::Label::new(RichText::new(opts).monospace().small().color(ACCENT))
                                .truncate(),
                        );
                        if ui.small_button("Copy").clicked() {
                            ui.ctx().copy_text(opts.to_string());
                        }
                    });
                } else if d.loader_version.is_some()
                    && d.target.via_steam
                    && d.target.steam_launch_options().is_none()
                {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Steam starts {loader} automatically now."))
                            .small()
                            .color(theme::TEXT_MUTED),
                    );
                }
            });

            theme::section(ui, "Drag & Drop Mods", |ui| {
                let (rect, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), 112.0),
                    Sense::hover(),
                );
                let active_drop = hovering && !running;
                let stroke_color = if active_drop {
                    ACCENT
                } else {
                    theme::BORDER_STRONG
                };
                let painter = ui.painter_at(rect.expand(2.0));
                painter.rect_filled(
                    rect,
                    CornerRadius::same(10),
                    if active_drop {
                        theme::ACCENT_FILL
                    } else {
                        theme::BG_CANVAS
                    },
                );
                painter.rect_stroke(
                    rect,
                    CornerRadius::same(10),
                    Stroke::new(if active_drop { 2.0 } else { 1.2 }, stroke_color),
                    StrokeKind::Inside,
                );
                let text = if running {
                    "Close the game before changing mods".to_string()
                } else if d.adding {
                    "Installing mod files…".to_string()
                } else if hovering {
                    "Release to install mods".to_string()
                } else if is_skyrim {
                    "Drop Skyrim .zip / .7z mods or folders".to_string()
                } else {
                    "Drop Stardew .zip / .7z mods or folders".to_string()
                };
                painter.text(
                    rect.center() - Vec2::new(0.0, 12.0),
                    Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(14.5),
                    if active_drop { ACCENT } else { theme::TEXT_PRIMARY },
                );
                painter.text(
                    rect.center() + Vec2::new(0.0, 12.0),
                    Align2::CENTER_CENTER,
                    if is_skyrim {
                        "Data/ archives, loose .esp/.esm/.esl, or SKSE .7z"
                    } else {
                        "Nexus Mods archives — drop updates to replace"
                    },
                    FontId::proportional(11.5),
                    theme::TEXT_MUTED,
                );
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!running && !d.adding, egui::Button::new("📁 Browse files…"))
                        .clicked()
                    {
                        *action = Some("browse");
                    }
                    if ui
                        .add_enabled(!running && !d.adding, egui::Button::new("📂 Add folder…"))
                        .clicked()
                    {
                        *action = Some("browse-folder");
                    }
                    if d.adding {
                        ui.spinner();
                    }
                });
                for (file, msg, error) in &d.results {
                    let color = if *error { ERROR } else { OK };
                    ui.add(
                        egui::Label::new(RichText::new(format!("{file}: {msg}")).small().color(color))
                            .wrap(),
                    );
                }
            });
        };

        // Right column: spacious full-height Installed Mods list (and Plugins sub-tab for Skyrim).
        let render_right_list = |ui: &mut egui::Ui,
                                 mod_search: &mut String,
                                 subtab: &mut ModSubTab,
                                 toggle: &mut Option<(ModInfo, bool)>,
                                 remove_mod: &mut Option<ModInfo>,
                                 confirm_remove: &mut Option<PathBuf>,
                                 plugin_toggle: &mut Option<(String, bool)>,
                                 plugin_move: &mut Option<(String, isize)>| {
            let count = d.mods.len();
            let on = d.mods.iter().filter(|m| m.enabled).count();
            let p_on = d.plugins.iter().filter(|p| p.enabled).count();
            let p_total = d.plugins.len();

            egui::Frame::NONE
                .fill(theme::BG_SURFACE)
                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(ui.available_height());

                    ui.horizontal(|ui| {
                        if is_skyrim {
                            if theme::nav_pill(
                                ui,
                                &format!("Installed Mods ({on}/{count})"),
                                *subtab == ModSubTab::Mods,
                                None,
                            )
                            .clicked()
                            {
                                *subtab = ModSubTab::Mods;
                            }
                            if theme::nav_pill(
                                ui,
                                &format!("Plugins & Load Order ({p_on}/{p_total})"),
                                *subtab == ModSubTab::Plugins,
                                None,
                            )
                            .clicked()
                            {
                                *subtab = ModSubTab::Plugins;
                            }
                        } else {
                            *subtab = ModSubTab::Mods;
                            ui.label(
                                RichText::new(format!("Installed Mods ({on} of {count} active)"))
                                    .size(16.0)
                                    .strong()
                                    .color(theme::TEXT_PRIMARY),
                            );
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add(
                                egui::TextEdit::singleline(mod_search)
                                    .hint_text("🔍 Filter…")
                                    .desired_width(170.0),
                            );
                        });
                    });
                    ui.add_space(10.0);
                    ui.separator();
                    ui.add_space(10.0);

                    let q = normalize(mod_search);
                    match *subtab {
                        ModSubTab::Mods => {
                            let filtered: Vec<&ModInfo> = d
                                .mods
                                .iter()
                                .filter(|m| q.is_empty() || normalize(&m.name).contains(&q))
                                .collect();
                            if d.mods.is_empty() {
                                ui.add_space(32.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("No mods installed yet")
                                            .size(16.0)
                                            .strong()
                                            .color(theme::TEXT_PRIMARY),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new("Drop a mod .zip or .7z into the box on the left, or browse for files.")
                                            .color(theme::TEXT_MUTED),
                                    );
                                });
                            } else if filtered.is_empty() {
                                ui.label(
                                    RichText::new("No installed mods match that filter.")
                                        .color(theme::TEXT_MUTED),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("mods_list_full_scroll")
                                    .auto_shrink(false)
                                    .show(ui, |ui| {
                                        for m in filtered {
                                            egui::Frame::NONE
                                                .fill(theme::BG_COMPONENT)
                                                .stroke(Stroke::new(
                                                    1.0,
                                                    if m.enabled {
                                                        ACCENT.gamma_multiply(0.45)
                                                    } else {
                                                        theme::BORDER_SUBTLE
                                                    },
                                                ))
                                                .corner_radius(CornerRadius::same(10))
                                                .inner_margin(Margin::symmetric(14, 11))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        let mut enabled = m.enabled;
                                                        if ui
                                                            .add_enabled(
                                                                !running,
                                                                egui::Checkbox::without_text(&mut enabled),
                                                            )
                                                            .on_hover_text(if m.enabled {
                                                                "Deactivate mod (keeps staged files)"
                                                            } else {
                                                                "Activate mod"
                                                            })
                                                            .changed()
                                                        {
                                                            *toggle = Some((m.clone(), enabled));
                                                        }
                                                        ui.add_space(4.0);
                                                        ui.label(
                                                            RichText::new(&m.name)
                                                                .size(14.5)
                                                                .strong()
                                                                .color(if m.enabled {
                                                                    theme::TEXT_PRIMARY
                                                                } else {
                                                                    theme::TEXT_MUTED
                                                                }),
                                                        );
                                                        theme::badge(
                                                            ui,
                                                            if m.enabled { "Active" } else { "Off" },
                                                            if m.enabled { OK } else { theme::TEXT_MUTED },
                                                        );
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                if confirm_remove.as_ref()
                                                                    == Some(&m.folder)
                                                                {
                                                                    if ui
                                                                        .add_enabled(
                                                                            !running,
                                                                            egui::Button::new(
                                                                                RichText::new("Confirm")
                                                                                    .color(ERROR),
                                                                            ),
                                                                        )
                                                                        .clicked()
                                                                    {
                                                                        *remove_mod = Some(m.clone());
                                                                    }
                                                                    if ui.button("Cancel").clicked() {
                                                                        *confirm_remove = None;
                                                                    }
                                                                } else if ui
                                                                    .add_enabled(
                                                                        !running,
                                                                        egui::Button::new(
                                                                            RichText::new("Remove")
                                                                                .color(theme::TEXT_MUTED),
                                                                        ),
                                                                    )
                                                                    .clicked()
                                                                {
                                                                    *confirm_remove =
                                                                        Some(m.folder.clone());
                                                                }
                                                            },
                                                        );
                                                    });

                                                    let mut parts = Vec::new();
                                                    if !m.version.is_empty() {
                                                        parts.push(format!("v{}", m.version.trim_start_matches('v')));
                                                    }
                                                    if !m.author.is_empty() {
                                                        parts.push(format!("by {}", m.author));
                                                    }
                                                    if m.file_count > 0 {
                                                        parts.push(format!(
                                                            "{} file{}",
                                                            m.file_count,
                                                            if m.file_count == 1 { "" } else { "s" }
                                                        ));
                                                    }
                                                    if !m.plugins.is_empty() {
                                                        parts.push(m.plugins.join(", "));
                                                    }
                                                    if !parts.is_empty() {
                                                        ui.add_space(4.0);
                                                        ui.horizontal(|ui| {
                                                            ui.add_space(28.0);
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(parts.join("  ·  "))
                                                                        .small()
                                                                        .color(theme::TEXT_MUTED),
                                                                )
                                                                .wrap(),
                                                            );
                                                        });
                                                    }
                                                });
                                            ui.add_space(8.0);
                                        }
                                    });
                            }
                        }
                        ModSubTab::Plugins => {
                            if d.target.plugins_txt_path().is_none() {
                                ui.label(
                                    RichText::new("Launch the game once to initialize its Wine/Proton prefix so plugins.txt can be managed.")
                                        .color(theme::WARN),
                                );
                                ui.add_space(8.0);
                            }
                            let filtered_plugins: Vec<&SkyrimPlugin> = d
                                .plugins
                                .iter()
                                .filter(|p| q.is_empty() || normalize(&p.name).contains(&q))
                                .collect();
                            if filtered_plugins.is_empty() {
                                ui.label(
                                    RichText::new("No .esp / .esm / .esl plugins found.")
                                        .color(theme::TEXT_MUTED),
                                );
                            } else {
                                egui::ScrollArea::vertical()
                                    .id_salt("skyrim_plugins_full_scroll")
                                    .auto_shrink(false)
                                    .show(ui, |ui| {
                                        for p in filtered_plugins {
                                            egui::Frame::NONE
                                                .fill(theme::BG_COMPONENT)
                                                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::symmetric(12, 8))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        let mut enabled = p.enabled;
                                                        let check = ui.add_enabled(
                                                            !running && !p.is_base,
                                                            egui::Checkbox::without_text(&mut enabled),
                                                        );
                                                        if check.changed() {
                                                            *plugin_toggle =
                                                                Some((p.name.clone(), enabled));
                                                        }
                                                        ui.add_space(4.0);
                                                        ui.label(if p.enabled {
                                                            RichText::new(&p.name)
                                                                .size(14.0)
                                                                .strong()
                                                                .color(theme::TEXT_PRIMARY)
                                                        } else {
                                                            RichText::new(&p.name)
                                                                .size(14.0)
                                                                .color(theme::TEXT_MUTED)
                                                        });
                                                        if p.is_base {
                                                            theme::badge(
                                                                ui,
                                                                "Base Master",
                                                                theme::TEXT_MUTED,
                                                            );
                                                        } else {
                                                            ui.with_layout(
                                                                Layout::right_to_left(Align::Center),
                                                                |ui| {
                                                                    if ui
                                                                        .add_enabled(
                                                                            !running,
                                                                            egui::Button::new("↓"),
                                                                        )
                                                                        .on_hover_text(
                                                                            "Move lower in load order",
                                                                        )
                                                                        .clicked()
                                                                    {
                                                                        *plugin_move =
                                                                            Some((p.name.clone(), 1));
                                                                    }
                                                                    if ui
                                                                        .add_enabled(
                                                                            !running,
                                                                            egui::Button::new("↑"),
                                                                        )
                                                                        .on_hover_text(
                                                                            "Move higher in load order",
                                                                        )
                                                                        .clicked()
                                                                    {
                                                                        *plugin_move = Some((
                                                                            p.name.clone(),
                                                                            -1,
                                                                        ));
                                                                    }
                                                                },
                                                            );
                                                        }
                                                    });
                                                });
                                            ui.add_space(6.0);
                                        }
                                    });
                            }
                        }
                    }
                });
        };

        if ui.available_width() >= 900.0 {
            let total_h = ui.available_height();
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(380.0, total_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("mods_left_col_scroll")
                            .auto_shrink(false)
                            .show(ui, |ui| {
                                render_left_controls(ui, &mut action, &mut mods_off);
                            });
                    },
                );
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), total_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        render_right_list(
                            ui,
                            &mut mod_search,
                            &mut subtab,
                            &mut toggle,
                            &mut remove_mod,
                            &mut confirm_remove,
                            &mut plugin_toggle,
                            &mut plugin_move,
                        );
                    },
                );
            });
        } else {
            egui::ScrollArea::vertical()
                .id_salt("mods_narrow_scroll")
                .auto_shrink(false)
                .show(ui, |ui| {
                    render_left_controls(ui, &mut action, &mut mods_off);
                    render_right_list(
                        ui,
                        &mut mod_search,
                        &mut subtab,
                        &mut toggle,
                        &mut remove_mod,
                        &mut confirm_remove,
                        &mut plugin_toggle,
                        &mut plugin_move,
                    );
                });
        }

        if let Some(d) = &mut self.mods {
            d.confirm_remove = confirm_remove;
            d.mod_search = mod_search;
            d.subtab = subtab;
        }
        if back_to_library {
            self.mods = None;
            return;
        }
        if let Some(gid) = switch_to {
            self.open_mods(&gid);
            return;
        }
        if mods_off != game.mods_off
            && let Some(g) = self.lib.get_mut(&id)
        {
            g.mods_off = mods_off;
            self.dirty = true;
        }
        if let Some((m, on)) = toggle {
            if let Some(d) = &self.mods
                && let Err(e) = mods::set_enabled_for_target(&d.target, &m, on)
            {
                self.set_status(format!("Couldn't change {}: {e}", m.name), true);
            }
            self.refresh_mods();
        }
        if let Some(m) = remove_mod {
            if let Some(d) = &self.mods {
                match mods::remove_for_target(&d.target, &m) {
                    Ok(()) => self.set_status(format!("Removed mod {}.", m.name), false),
                    Err(e) => self.set_status(e, true),
                }
            }
            self.refresh_mods();
        }
        if let Some((pname, on)) = plugin_toggle {
            if let Some(d) = &self.mods
                && let Err(e) = mods::set_skyrim_plugin_enabled(&d.target, &pname, on)
            {
                self.set_status(e, true);
            }
            self.refresh_mods();
        }
        if let Some((pname, delta)) = plugin_move {
            if let Some(d) = &self.mods
                && let Err(e) = mods::move_skyrim_plugin(&d.target, &pname, delta)
            {
                self.set_status(e, true);
            }
            self.refresh_mods();
        }
        match action {
            Some("play") => self.play(&id),
            Some("stop") => self.stop_game(&id),
            Some("install") => {
                if let Some(rel) = latest {
                    self.install_loader(rel);
                }
            }
            Some("pick-loader") => self.pick_loader_archive(loader),
            Some("recheck") => {
                if let Some(d) = &self.mods {
                    let target = d.target.clone();
                    self.fetch_loader_release(id, target);
                }
            }
            Some("enable-all") | Some("disable-all") => {
                let enable = action == Some("enable-all");
                if let Some(d) = &self.mods {
                    let target = d.target.clone();
                    let list = d.mods.clone();
                    for m in list {
                        if m.enabled != enable
                            && let Err(e) = mods::set_enabled_for_target(&target, &m, enable)
                        {
                            self.set_status(format!("Couldn't change {}: {e}", m.name), true);
                            break;
                        }
                    }
                }
                self.refresh_mods();
            }
            Some("browse") => self.pick_mods(false),
            Some("browse-folder") => self.pick_mods(true),
            Some("folder") => {
                if let Some(d) = &self.mods {
                    let dir = d.target.mods_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    launch::open_path(&dir);
                }
            }
            Some("data-folder") => {
                if let Some(d) = &self.mods {
                    let dir = d.target.data_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    launch::open_path(&dir);
                }
            }
            _ => {}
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
        self.wayland_drops();
        if self.last_downloads_check.elapsed() > Duration::from_secs(30) {
            self.check_downloads();
        } else if self.last_activity_check.elapsed() > Duration::from_secs(3) {
            self.refresh_activity();
        }
        // Look more often while something could change soon: a prompt that must hide
        // when an installer starts, a game running (for Stop), or a download in progress.
        let busy = !self.running.is_empty()
            || !self.prompts.is_empty()
            || self.activity.installing()
            || !self.activity.steam_running.is_empty()
            || self.loader.progress.is_some();
        ctx.request_repaint_after(Duration::from_secs(if busy { 3 } else { 30 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.check_mods_tab();
        egui::Panel::top("top")
            .frame(theme::bar_frame(theme::BG_HEADER, true))
            .show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("status")
            .frame(theme::bar_frame(theme::BG_HEADER, false))
            .show(ui, |ui| self.status_bar(ui));
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(theme::BG_CANVAS).inner_margin(Margin::symmetric(18, 12)))
            .show(ui, |ui| match self.tab {
                Tab::Library => self.library_tab(ui),
                Tab::Mods => self.mods_tab(ui),
                Tab::Updates => self.updates_tab(ui),
                Tab::Settings => self.settings_tab(ui),
            });
        self.dialogs(&ctx);
        theme::window_frame_and_resize(&ctx);
        if self.dirty {
            self.save();
        }
    }
}

/// Paints a card's cover art (or initials fallback) inside `img_rect`.
fn paint_card_cover(
    ui: &egui::Ui,
    painter: &egui::Painter,
    img_rect: egui::Rect,
    name: &str,
    art: Option<&Path>,
) {
    let radius = CornerRadius::same(12);
    painter.rect_filled(img_rect, radius, tile_color(name));

    let mut is_cover = false;
    if let Some(art_path) = art {
        let image = egui::Image::new(format!("file://{}", art_path.display())).corner_radius(12);
        if let Ok(poll) = image.load_for_size(ui.ctx(), img_rect.size())
            && let Some(size) = poll.size()
        {
            let aspect = size.x / size.y.max(1.0);
            is_cover = (aspect - 2.0 / 3.0).abs() < 0.08;
            let target = if is_cover {
                img_rect
            } else if size.x <= 300.0 && (aspect - 1.0).abs() < 0.2 {
                let side = size.x.clamp(64.0, 112.0);
                egui::Rect::from_center_size(
                    img_rect.center() - Vec2::new(0.0, 30.0),
                    Vec2::splat(side),
                )
            } else {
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
            initials(name),
            FontId::proportional(44.0),
            Color32::from_white_alpha(200),
        );
    }
    if !is_cover {
        let galley = painter.layout(
            name.to_string(),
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
}

/// Cover-art card used in the Moddable Games Library grid.
fn mod_library_card(
    ui: &mut egui::Ui,
    name: &str,
    edition_line: &str,
    status_line: &str,
    art: Option<&Path>,
    loader_ok: bool,
    running: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(CARD_W, CARD_IMG_H + 64.0), Sense::click());
    let img_rect = egui::Rect::from_min_size(rect.min, Vec2::new(CARD_W, CARD_IMG_H));
    let hovered = resp.hovered();
    let painter = ui.painter_at(rect);
    let radius = CornerRadius::same(12);

    paint_card_cover(ui, &painter, img_rect, name, art);

    if running {
        painter.rect_filled(img_rect, radius, Color32::from_black_alpha(130));
        painter.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            "▶ Running",
            FontId::proportional(17.0),
            OK,
        );
    } else if hovered {
        painter.rect_filled(img_rect, radius, Color32::from_black_alpha(120));
        painter.circle_filled(img_rect.center(), 28.0, ACCENT);
        painter.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            "🔧",
            FontId::proportional(24.0),
            theme::ACCENT_TEXT,
        );
    }

    painter.rect_stroke(
        img_rect,
        radius,
        if hovered {
            Stroke::new(2.0, ACCENT)
        } else {
            Stroke::new(1.0, theme::BORDER_SUBTLE)
        },
        StrokeKind::Outside,
    );

    let text_rect =
        egui::Rect::from_min_max(egui::pos2(rect.left(), img_rect.bottom() + 6.0), rect.max);
    let mut text_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    text_ui.spacing_mut().item_spacing.y = 1.0;
    text_ui.add(
        egui::Label::new(
            RichText::new(name)
                .strong()
                .color(theme::TEXT_PRIMARY),
        )
        .truncate()
        .selectable(false),
    );
    text_ui.add(
        egui::Label::new(
            RichText::new(edition_line)
                .small()
                .color(theme::TEXT_MUTED),
        )
        .truncate()
        .selectable(false),
    );
    text_ui.add(
        egui::Label::new(
            RichText::new(status_line)
                .small()
                .color(if loader_ok { OK } else { ACCENT }),
        )
        .truncate()
        .selectable(false),
    );

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Draws one COSMIC-styled game tile. Returns what the user clicked, if anything.
fn game_card(ui: &mut egui::Ui, card: &CardView) -> Option<CardAction> {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(CARD_W, CARD_IMG_H + 48.0), Sense::click());
    let img_rect = egui::Rect::from_min_size(rect.min, Vec2::new(CARD_W, CARD_IMG_H));
    let hovered = resp.hovered();

    // Reserve clickable corner pills on hover (Mods / Properties) before painting the cover.
    let mut action = None;
    let mods_pill_rect = egui::Rect::from_min_size(
        egui::pos2(img_rect.left() + 8.0, img_rect.top() + 8.0),
        Vec2::new(62.0, 24.0),
    );
    let props_pill_rect = egui::Rect::from_min_size(
        egui::pos2(img_rect.right() - 32.0, img_rect.top() + 8.0),
        Vec2::new(24.0, 24.0),
    );
    let mods_resp = if card.moddable {
        Some(ui.interact(
            mods_pill_rect,
            ui.scope_id().with(("card-mods", &card.id)),
            Sense::click(),
        ))
    } else {
        None
    };
    let props_resp = ui.interact(
        props_pill_rect,
        ui.scope_id().with(("card-props", &card.id)),
        Sense::click(),
    );
    let any_hover = hovered
        || props_resp.hovered()
        || mods_resp.as_ref().is_some_and(egui::Response::hovered);

    let painter = ui.painter_at(rect);
    let radius = CornerRadius::same(12);
    paint_card_cover(ui, &painter, img_rect, &card.name, card.art.as_deref());

    if card.missing {
        painter.rect_filled(img_rect, radius, Color32::from_black_alpha(170));
        painter.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            "Files missing",
            FontId::proportional(16.0),
            ERROR,
        );
    } else if card.running {
        painter.rect_filled(img_rect, radius, Color32::from_black_alpha(130));
        painter.text(
            img_rect.center(),
            Align2::CENTER_CENTER,
            if card.stopping {
                "Stopping…"
            } else {
                "▶ Running"
            },
            FontId::proportional(17.0),
            if card.stopping { ERROR } else { OK },
        );
    } else if any_hover {
        painter.rect_filled(img_rect, radius, Color32::from_black_alpha(115));
        painter.circle_filled(img_rect.center(), 28.0, ACCENT);
        painter.text(
            img_rect.center() + Vec2::new(2.0, 0.0),
            Align2::CENTER_CENTER,
            "▶",
            FontId::proportional(25.0),
            theme::ACCENT_TEXT,
        );
    }

    // Show clickable Mod badge + Properties gear pill on hover (or subtle Mod indicator at rest).
    if let Some(mresp) = &mods_resp {
        let pill_fill = if mresp.hovered() {
            ACCENT
        } else if any_hover {
            Color32::from_rgba_unmultiplied(24, 28, 34, 225)
        } else {
            Color32::from_rgba_unmultiplied(24, 28, 34, 185)
        };
        let text_col = if mresp.hovered() {
            theme::ACCENT_TEXT
        } else {
            ACCENT
        };
        painter.rect_filled(mods_pill_rect, CornerRadius::same(255), pill_fill);
        painter.rect_stroke(
            mods_pill_rect,
            CornerRadius::same(255),
            Stroke::new(1.0, ACCENT.gamma_multiply(0.7)),
            StrokeKind::Inside,
        );
        painter.text(
            mods_pill_rect.center(),
            Align2::CENTER_CENTER,
            "🔧 Mods",
            FontId::proportional(11.5),
            text_col,
        );
    }
    if any_hover {
        let p_fill = if props_resp.hovered() {
            theme::BG_CONTROL_HOVER
        } else {
            Color32::from_rgba_unmultiplied(24, 28, 34, 220)
        };
        painter.rect_filled(props_pill_rect, CornerRadius::same(255), p_fill);
        painter.rect_stroke(
            props_pill_rect,
            CornerRadius::same(255),
            Stroke::new(1.0, theme::BORDER_STRONG),
            StrokeKind::Inside,
        );
        painter.text(
            props_pill_rect.center(),
            Align2::CENTER_CENTER,
            "⚙",
            FontId::proportional(13.0),
            theme::TEXT_PRIMARY,
        );
    }

    painter.rect_stroke(
        img_rect,
        radius,
        if any_hover {
            Stroke::new(2.0, ACCENT)
        } else {
            Stroke::new(1.0, theme::BORDER_SUBTLE)
        },
        StrokeKind::Outside,
    );

    let text_rect =
        egui::Rect::from_min_max(egui::pos2(rect.left(), img_rect.bottom() + 6.0), rect.max);
    let mut text_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    text_ui.spacing_mut().item_spacing.y = 1.0;
    text_ui.add(
        egui::Label::new(
            RichText::new(&card.name)
                .strong()
                .color(theme::TEXT_PRIMARY),
        )
        .truncate()
        .selectable(false),
    );
    text_ui.add(
        egui::Label::new(
            RichText::new(&card.subtitle)
                .small()
                .color(theme::TEXT_MUTED),
        )
        .truncate()
        .selectable(false),
    );

    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if mods_resp
        .as_ref()
        .is_some_and(|r| r.clone().on_hover_cursor(egui::CursorIcon::PointingHand).clicked())
    {
        action = Some(CardAction::Mods(card.id.clone()));
    } else if props_resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        action = Some(CardAction::Props(card.id.clone()));
    } else if resp.clicked() {
        action = Some(CardAction::Play(card.id.clone()));
    }
    resp.context_menu(|ui| {
        let id = || card.id.clone();
        if card.running {
            let label = if card.stopping {
                "■ Stopping…"
            } else {
                "■ Stop"
            };
            if ui
                .add_enabled(
                    !card.stopping,
                    egui::Button::new(RichText::new(label).color(ERROR)),
                )
                .on_hover_text("End the game and everything it started")
                .clicked()
            {
                action = Some(CardAction::Stop(id()));
            }
        } else if ui.button("▶ Play").clicked() {
            action = Some(CardAction::Play(id()));
        }
        if card.moddable && ui.button("🔧 Mods…").clicked() {
            action = Some(CardAction::Mods(id()));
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
    theme::section(ui, title, body);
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

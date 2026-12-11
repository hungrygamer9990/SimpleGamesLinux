//! The window: Library, Updates and Settings tabs.

use crate::art;
use crate::deps;
use crate::launch::{self, LaunchEnv};
use crate::log;
use crate::model::*;
use crate::mods::{self, LoaderRelease, ModInfo, ModTarget, Moddable, Platform, SkyrimPlugin};
use crate::nexus::{
    self, CollectionFetchError, CollectionSource, CollectionSpec, DepKind, MissingDep, NexusUser,
    NxmLink,
};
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
    /// An `nxm://` link received from CLI or Unix socket.
    NxmReceived(String),
    NxmInstalled {
        game_id: String,
        mod_id: u64,
        label: String,
        result: Result<Vec<String>, String>,
    },
    /// Requirements of some mods that aren't installed. `auto` checks (after an
    /// install) stay quiet when nothing is missing.
    DepsChecked {
        game_id: String,
        label: String,
        auto: bool,
        result: Result<Vec<MissingDep>, String>,
    },
    /// Requirements downloaded with a Premium key, each with how it went.
    DepsInstalled {
        game_id: String,
        label: String,
        results: Vec<(MissingDep, Result<Vec<String>, String>)>,
    },
    /// The animation generator closed; `generated` if it rewrote the behavior files.
    BehaviorsDone {
        game_id: String,
        tool: &'static str,
        generated: bool,
    },
    /// A requirement the user downloaded by hand into ~/Downloads was installed.
    DepFromDownloads {
        game_id: String,
        mod_id: u64,
        result: Result<Vec<String>, String>,
    },
    NexusValidated(Result<NexusUser, String>),
    CollectionLoaded {
        game_id: String,
        source: CollectionLoadSource,
        result: Result<CollectionSpec, CollectionFetchError>,
    },
    PickedCollectionArchive(Option<PathBuf>),
    PickedCollectionModArchive(usize, Option<PathBuf>),
    CollectionModDone {
        generation: u64,
        idx: usize,
        result: Result<Vec<String>, String>,
    },
    ModsWiped {
        game_id: String,
        result: Result<usize, String>,
    },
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
    Collections,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ColModStatus {
    Pending,
    WaitingBrowser,
    Downloading,
    ReadyToInstall(PathBuf),
    Installing,
    Installed,
    Skipped,
    Failed(String),
}

#[derive(Clone)]
enum CollectionLoadSource {
    Remote {
        domain: Option<String>,
        slug: String,
        revision: Option<u32>,
    },
    Archive,
}

enum AdultPromptAction {
    Remote {
        game_id: String,
        domain: Option<String>,
        slug: String,
        revision: Option<u32>,
    },
    Loaded {
        game_id: String,
        spec: CollectionSpec,
    },
}

struct CollectionState {
    game_id: String,
    target: ModTarget,
    spec: CollectionSpec,
    statuses: Vec<ColModStatus>,
    include_optional: bool,
    auto_open_next: bool,
    queue_running: bool,
    waiting_idx: Option<usize>,
    waiting_opened_at: Option<std::time::SystemTime>,
    waiting_known_temp: HashSet<PathBuf>,
    opened_in_browser: HashSet<usize>,
    cancel_flag: Arc<AtomicBool>,
    dl_progress: Arc<(AtomicU64, AtomicU64)>,
    generation: u64,
    last_scan: Instant,
}

/// Missing requirements, listed for the user to get (free account) or what's left after
/// Premium downloaded the rest.
struct DepsPrompt {
    game_id: String,
    target: ModTarget,
    /// What was installed/checked, e.g. "SkyUI".
    label: String,
    deps: Vec<MissingDep>,
    /// Nexus mod IDs installed since the list was made.
    done: HashSet<u64>,
    /// Being installed from ~/Downloads right now.
    installing: HashSet<u64>,
    /// Nexus mod IDs whose page was opened from this list.
    opened: HashSet<u64>,
    last_scan: Instant,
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
    /// Skyrim only: what SKSE said at the last game start, Address Library coverage,
    /// and the animation generator's state.
    skse_report: Option<mods::SkseReport>,
    addrlib_ok: Option<bool>,
    behaviors: Option<mods::BehaviorState>,
    /// Turned-on mods with 32-bit (Skyrim LE) animation files: (folder, name, count).
    le_animation_mods: Vec<(PathBuf, String, usize)>,
    /// Active staged mods owning each failing SKSE plugin DLL (lowercase file -> mods).
    skse_plugin_owners: HashMap<String, Vec<ModInfo>>,
    show_all_plugin_issues: bool,
}

/// Pre-launch warning when Skyrim still has incompatible SKSE DLLs from the last start.
struct SkseLaunchPrompt {
    game_id: String,
    target: ModTarget,
    issues: Vec<(mods::SksePluginIssue, Vec<ModInfo>)>,
}

struct WipeModsPrompt {
    game_id: String,
    game_name: String,
    target: ModTarget,
    count: usize,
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
    /// Nexus Mods account check & collection installer state.
    nexus_user: Option<Result<NexusUser, String>>,
    nexus_checking: bool,
    nexus_key_visible: bool,
    collection_input: String,
    collection_loading: bool,
    collection: Option<CollectionState>,
    adult_confirmed_18: bool,
    adult_prompt: Option<AdultPromptAction>,
    /// Games whose mod requirements are being looked up / downloaded right now.
    deps_checking: HashSet<String>,
    deps_downloading: HashSet<String>,
    deps_prompt: Option<DepsPrompt>,
    /// Games whose animation generator (Nemesis/Pandora/FNIS) is open right now.
    behaviors_running: HashSet<String>,
    skse_launch_prompt: Option<SkseLaunchPrompt>,
    wipe_mods_prompt: Option<WipeModsPrompt>,
    wiping_mods: bool,
    /// The Log console (hidden until opened from the status bar or F12).
    console_open: bool,
    console_filter: String,
    console_errors_only: bool,
    /// Errors already seen, so the Log button only flags new ones.
    console_seen_errors: u64,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_nxm: Option<String>) -> Self {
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
            nexus_user: None,
            nexus_checking: false,
            nexus_key_visible: false,
            collection_input: String::new(),
            collection_loading: false,
            collection: None,
            adult_confirmed_18: false,
            adult_prompt: None,
            deps_checking: HashSet::new(),
            deps_downloading: HashSet::new(),
            deps_prompt: None,
            behaviors_running: HashSet::new(),
            skse_launch_prompt: None,
            wipe_mods_prompt: None,
            wiping_mods: false,
            console_open: false,
            console_filter: String::new(),
            console_errors_only: false,
            console_seen_errors: 0,
        };
        {
            let tx = app.tx.clone();
            let ctx = app.ctx.clone();
            nexus::spawn_nxm_listener(app.paths.data.join("nxm.sock"), move |uri| {
                let _ = tx.send(Msg::NxmReceived(uri));
                ctx.request_repaint();
            });
        }
        if let Some(uri) = initial_nxm {
            let _ = app.tx.send(Msg::NxmReceived(uri));
        }
        if !app.lib.settings.nexus_api_key.trim().is_empty() {
            app.check_nexus_key();
        }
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
        let text = text.into();
        if error {
            log::error(&text);
        } else {
            log::info(&text);
        }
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
        if let Some(target) = self.mod_target(id)
            && target.game.is_skyrim()
            && !game.mods_off
            && target.loader_version().is_some()
            && let Some(report) = mods::read_skse_report(&target)
            && !report.issues.is_empty()
        {
            let issues = report
                .issues
                .into_iter()
                .map(|issue| {
                    let owners = mods::mods_owning_skse_plugin(&target, &issue.file);
                    (issue, owners)
                })
                .collect();
            self.skse_launch_prompt = Some(SkseLaunchPrompt {
                game_id: id.to_string(),
                target,
                issues,
            });
            return;
        }
        self.play_confirmed(id);
    }

    fn play_confirmed(&mut self, id: &str) {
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
        if self.mods.as_ref().is_some_and(|d| d.id == id) {
            self.refresh_skyrim_health();
        }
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
                    let mut nexus_pairs: Vec<(u64, Vec<String>)> = Vec::new();
                    for (file, r) in &results {
                        match r {
                            Ok(names) => {
                                log::info(format!("Added {} from {file}", names.join(", ")));
                                if let Some(id) = nexus::mod_id_from_archive_name(file) {
                                    nexus_pairs.push((id, names.clone()));
                                }
                            }
                            Err(e) => log::error(format!("{file}: {e}")),
                        }
                    }
                    if !nexus_pairs.is_empty()
                        && let Some(d) = &self.mods
                    {
                        let (gid, target) = (d.id.clone(), d.target.clone());
                        let mut nexus_ids = Vec::with_capacity(nexus_pairs.len());
                        for (id, names) in &nexus_pairs {
                            mods::record_installed_nexus_id_for(&target, *id, names);
                            self.mark_dep_done(&gid, *id);
                            nexus_ids.push(*id);
                        }
                        let label = if nexus_ids.len() == 1 {
                            format!("mod #{}", nexus_ids[0])
                        } else {
                            format!("{} mods", nexus_ids.len())
                        };
                        self.check_requirements(&gid, target, nexus_ids, label, true);
                    }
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
                Msg::ModsWiped { game_id, result } => {
                    self.wiping_mods = false;
                    match result {
                        Ok(n) => {
                            if let Some(d) = &mut self.mods
                                && d.id == game_id
                            {
                                d.results.clear();
                            }
                            if let Some(col) = &mut self.collection
                                && col.game_id == game_id
                            {
                                for st in &mut col.statuses {
                                    if *st == ColModStatus::Installed {
                                        *st = ColModStatus::Pending;
                                    }
                                }
                                col.opened_in_browser.clear();
                            }
                            if self.mods.as_ref().is_some_and(|d| d.id == game_id) {
                                self.refresh_mods();
                            }
                            self.set_status(
                                format!("Wiped {n} mod(s). Ready to start from scratch."),
                                false,
                            );
                        }
                        Err(e) => self.set_status(format!("Couldn't wipe mods: {e}"), true),
                    }
                }
                Msg::NxmReceived(uri) => self.handle_nxm_uri(&uri),
                Msg::NxmInstalled {
                    game_id,
                    mod_id,
                    label,
                    result,
                } => {
                    match result {
                        Ok(names) => {
                            let shown = names.join(", ");
                            self.set_status(format!("Installed {shown} from Nexus."), false);
                            if let Some(target) = self.mod_target(&game_id) {
                                mods::record_installed_nexus_id_for(&target, mod_id, &names);
                                self.mark_dep_done(&game_id, mod_id);
                                self.check_requirements(&game_id, target, vec![mod_id], shown, true);
                            }
                        }
                        Err(e) => {
                            self.set_status(format!("Nexus mod {label} failed: {e}"), true);
                        }
                    }
                    if self.mods.as_ref().is_some_and(|d| d.id == game_id) {
                        self.refresh_mods();
                    }
                }
                Msg::DepsChecked {
                    game_id,
                    label,
                    auto,
                    result,
                } => self.on_deps_checked(game_id, label, auto, result),
                Msg::DepsInstalled {
                    game_id,
                    label,
                    results,
                } => self.on_deps_installed(game_id, label, results),
                Msg::BehaviorsDone {
                    game_id,
                    tool,
                    generated,
                } => {
                    self.behaviors_running.remove(&game_id);
                    if generated {
                        self.set_status(format!("{tool} generated your animations. Start the game to check them."), false);
                    } else {
                        self.set_status(
                            format!("{tool} closed without generating animations (the files didn't change). Open it again and run it to the end. Its output is in logs/behavior-generator.log."),
                            true,
                        );
                    }
                    if self.mods.as_ref().is_some_and(|d| d.id == game_id) {
                        self.refresh_skyrim_health();
                    }
                }
                Msg::DepFromDownloads {
                    game_id,
                    mod_id,
                    result,
                } => {
                    if let Some(p) = &mut self.deps_prompt {
                        p.installing.remove(&mod_id);
                    }
                    match result {
                        Ok(names) => {
                            self.set_status(format!("Installed requirement {}.", names.join(", ")), false);
                            self.mark_dep_done(&game_id, mod_id);
                        }
                        Err(e) => self.set_status(format!("Requirement mod #{mod_id} failed: {e}"), true),
                    }
                    if self.mods.as_ref().is_some_and(|d| d.id == game_id) {
                        self.refresh_mods();
                    }
                }
                Msg::NexusValidated(r) => {
                    self.nexus_checking = false;
                    if let Ok(u) = &r {
                        self.set_status(
                            format!(
                                "Nexus Mods connected: {} ({}).",
                                u.name,
                                if u.is_premium { "Premium API active" } else { "Free account" }
                            ),
                            false,
                        );
                    }
                    self.nexus_user = Some(r);
                }
                Msg::CollectionLoaded {
                    game_id,
                    source,
                    result,
                } => {
                    self.collection_loading = false;
                    match result {
                        Ok(spec) => {
                            if spec.adult_content && !self.adult_confirmed_18 {
                                self.adult_prompt = Some(AdultPromptAction::Loaded {
                                    game_id,
                                    spec,
                                });
                            } else {
                                self.on_collection_loaded(game_id, spec);
                            }
                        }
                        Err(CollectionFetchError::AdultContentBlocked) => {
                            if let CollectionLoadSource::Remote {
                                domain,
                                slug,
                                revision,
                            } = source
                            {
                                self.adult_prompt = Some(AdultPromptAction::Remote {
                                    game_id,
                                    domain,
                                    slug,
                                    revision,
                                });
                                self.set_status(
                                    "This collection contains adult content — waiting for 18+ confirmation.",
                                    false,
                                );
                            }
                        }
                        Err(CollectionFetchError::Other(e)) => {
                            self.set_status(format!("Couldn't load collection: {e}"), true);
                        }
                    }
                }
                Msg::PickedCollectionArchive(path) => {
                    if let (Some(path), Some(d)) = (path, &self.mods) {
                        let gid = d.id.clone();
                        let stage = self.paths.data.join("collections").join(&gid);
                        self.collection_loading = true;
                        self.spawn(move || Msg::CollectionLoaded {
                            game_id: gid,
                            source: CollectionLoadSource::Archive,
                            result: nexus::load_collection_archive(&path, &stage)
                                .map_err(CollectionFetchError::Other),
                        });
                    }
                }
                Msg::PickedCollectionModArchive(idx, path) => {
                    if let Some(path) = path {
                        self.install_collection_entry_from_path(idx, path);
                    }
                }
                Msg::CollectionModDone {
                    generation,
                    idx,
                    result,
                } => self.on_collection_mod_done(generation, idx, result),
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
            if !self.deps_checking.is_empty() {
                ui.spinner();
                ui.label(RichText::new("Checking mod requirements…").color(theme::TEXT_MUTED));
                ui.separator();
            }
            if !self.deps_downloading.is_empty() {
                ui.spinner();
                ui.label("Downloading mod requirements");
                ui.separator();
            }
            // Log console toggle, kept at the far right.
            let new_errors = log::counts().1.saturating_sub(self.console_seen_errors);
            let mut toggle = false;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = if self.console_open {
                    RichText::new("▾ Log").color(ACCENT)
                } else if new_errors > 0 {
                    RichText::new(format!("▸ Log ⚠ {new_errors}")).color(ERROR)
                } else {
                    RichText::new("▸ Log").color(theme::TEXT_MUTED)
                };
                if ui
                    .add(egui::Button::new(label).frame(false))
                    .on_hover_text("Show or hide the launcher log (F12)")
                    .clicked()
                {
                    toggle = true;
                }
                ui.separator();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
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
            });
            if toggle {
                self.toggle_console();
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

            section(ui, "Nexus Mods & Collections (Optional API Key)", |ui| {
                ui.label(
                    RichText::new("Collections work for free without an API key using your browser and automatic Downloads detection. Only add a personal API key if you want one-click Premium downloads or nxm:// links.")
                        .small()
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("API Key");
                    let edit = egui::TextEdit::singleline(&mut self.lib.settings.nexus_api_key)
                        .password(!self.nexus_key_visible)
                        .hint_text("Optional — paste from next.nexusmods.com/settings/api-keys")
                        .desired_width(340.0);
                    if ui.add(edit).changed() {
                        self.dirty = true;
                        self.nexus_user = None;
                    }
                    if ui
                        .button(if self.nexus_key_visible { "Hide" } else { "Show" })
                        .clicked()
                    {
                        self.nexus_key_visible = !self.nexus_key_visible;
                    }
                    if ui
                        .add_enabled(
                            !self.nexus_checking && !self.lib.settings.nexus_api_key.trim().is_empty(),
                            egui::Button::new("Verify"),
                        )
                        .clicked()
                    {
                        self.check_nexus_key();
                    }
                    if self.nexus_checking {
                        ui.spinner();
                    }
                });
                ui.horizontal(|ui| {
                    ui.hyperlink_to(
                        "Get a personal API key on Nexus Mods",
                        "https://next.nexusmods.com/settings/api-keys",
                    );
                    match &self.nexus_user {
                        Some(Ok(u)) => {
                            let kind = if u.is_premium {
                                "Premium — auto collection downloads enabled"
                            } else {
                                "Free account — nxm:// + browser queue enabled"
                            };
                            ui.label(
                                RichText::new(format!("✔ Signed in as {} ({kind})", u.name))
                                    .small()
                                    .color(OK),
                            );
                        }
                        Some(Err(e)) => {
                            ui.label(RichText::new(e).small().color(ERROR));
                        }
                        None => {}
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
        if self.wipe_mods_prompt.is_some() {
            self.wipe_mods_dialog(ctx);
        } else if self.skse_launch_prompt.is_some() {
            self.skse_launch_dialog(ctx);
        } else if self.deps_prompt.is_some() {
            self.deps_dialog(ctx);
        }
        if self.adult_prompt.is_some() {
            self.adult_confirm_dialog(ctx);
        } else if self.add.is_some() {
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

    fn skse_launch_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = self.skse_launch_prompt.as_ref() else {
            return;
        };
        let game_id = p.game_id.clone();
        let target = p.target.clone();
        let game_ver = target
            .game_version()
            .as_deref()
            .map(|v| v.trim_end_matches(".0").to_string())
            .unwrap_or_else(|| "this version".into());
        let has_owners = p.issues.iter().any(|(_, owners)| !owners.is_empty());

        #[derive(Clone, Copy)]
        enum Choice {
            DisableDllsAndPlay,
            TurnOffModsAndPlay,
            PlayAnyway,
            Cancel,
        }
        let mut choice: Option<Choice> = None;

        egui::Modal::new(egui::Id::unique("skse-launch-prompt")).show(ctx, |ui| {
            ui.set_width(540.0);
            ui.label(
                RichText::new("Incompatible SKSE plugins detected")
                    .size(18.0)
                    .strong()
                    .color(theme::WARN),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!(
                    "{} SKSE plugin DLL(s) failed to load at the last start on Skyrim {game_ver} and are still active in Data/SKSE/Plugins/. Launching now will trigger the SKSE Plugin Loader error popup.",
                    p.issues.len()
                ))
                .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .id_salt("skse_launch_prompt_scroll")
                .max_height(240.0)
                .show(ui, |ui| {
                    for (issue, owners) in &p.issues {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(format!("• {}", issue.file)).strong());
                            if !owners.is_empty() {
                                let names: Vec<&str> =
                                    owners.iter().map(|m| m.name.as_str()).collect();
                                ui.label(
                                    RichText::new(format!("({})", names.join(", ")))
                                        .small()
                                        .color(ACCENT),
                                );
                            }
                            ui.label(RichText::new(&issue.reason).small().color(theme::TEXT_MUTED));
                        });
                    }
                });
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add(theme::primary_button("Disable broken DLLs & Play"))
                    .on_hover_text("Renames those .dll files to .dll.disabled so SKSE skips them, keeping the rest of each mod intact")
                    .clicked()
                {
                    choice = Some(Choice::DisableDllsAndPlay);
                }
                if has_owners
                    && ui
                        .button("Turn off incompatible mods & Play")
                        .on_hover_text("Turns off each mod owning a broken DLL (and disables any remaining orphan DLLs)")
                        .clicked()
                {
                    choice = Some(Choice::TurnOffModsAndPlay);
                }
                if ui.button("Play anyway").clicked() {
                    choice = Some(Choice::PlayAnyway);
                }
                if ui.button("Cancel").clicked() {
                    choice = Some(Choice::Cancel);
                }
            });
        });

        let Some(choice) = choice else {
            return;
        };
        let prompt = self.skse_launch_prompt.take().unwrap();
        match choice {
            Choice::Cancel => {}
            Choice::PlayAnyway => self.play_confirmed(&game_id),
            Choice::DisableDllsAndPlay => {
                let mut disabled = 0usize;
                for (issue, _) in &prompt.issues {
                    if let Err(e) = mods::disable_skse_plugin_dll(&prompt.target, &issue.file) {
                        self.set_status(e, true);
                        self.refresh_mods();
                        return;
                    }
                    disabled += 1;
                }
                self.refresh_mods();
                self.set_status(
                    format!("Disabled {disabled} incompatible SKSE DLL(s); launching…"),
                    false,
                );
                self.play_confirmed(&game_id);
            }
            Choice::TurnOffModsAndPlay => {
                let mut turned_off: HashSet<PathBuf> = HashSet::new();
                for (issue, owners) in &prompt.issues {
                    if owners.is_empty() {
                        if let Err(e) = mods::disable_skse_plugin_dll(&prompt.target, &issue.file) {
                            self.set_status(e, true);
                            self.refresh_mods();
                            return;
                        }
                    } else {
                        for m in owners {
                            if turned_off.insert(m.folder.clone())
                                && let Err(e) =
                                    mods::set_enabled_for_target(&prompt.target, m, false)
                            {
                                self.set_status(format!("Couldn't turn off {}: {e}", m.name), true);
                                self.refresh_mods();
                                return;
                            }
                        }
                    }
                }
                self.refresh_mods();
                self.set_status(
                    format!(
                        "Turned off {} incompatible mod(s); launching…",
                        turned_off.len()
                    ),
                    false,
                );
                self.play_confirmed(&game_id);
            }
        }
    }

    fn wipe_mods_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = self.wipe_mods_prompt.as_ref() else {
            return;
        };
        let game_name = p.game_name.clone();
        let loader = p.target.game.loader();
        let count = p.count;
        let is_skyrim = p.target.game.is_skyrim();
        let mut confirm = false;
        let mut cancel = false;

        egui::Modal::new(egui::Id::unique("wipe-mods-prompt")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(
                RichText::new(format!("Wipe all mods for {game_name}?"))
                    .size(18.0)
                    .strong()
                    .color(ERROR),
            );
            ui.add_space(8.0);
            let what = if is_skyrim {
                format!(
                    "This will permanently delete all {count} staged mod(s), remove deployed mod files and leftover DLLs/behavior outputs from Data/, reset Plugins.txt, and clear recorded Nexus IDs so you can start from scratch."
                )
            } else {
                format!(
                    "This will permanently delete all {count} mod(s) in Mods/ and clear recorded Nexus IDs so you can start from scratch."
                )
            };
            ui.label(RichText::new(what).color(theme::TEXT_PRIMARY));
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Vanilla game files and {loader} are kept."))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui
                    .button(RichText::new("🗑 Yes, wipe all mods").strong().color(ERROR))
                    .clicked()
                {
                    confirm = true;
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });

        if cancel {
            self.wipe_mods_prompt = None;
            return;
        }
        if confirm {
            let p = self.wipe_mods_prompt.take().unwrap();
            self.wiping_mods = true;
            self.set_status(format!("Wiping all mods for {}…", p.game_name), false);
            let target = p.target;
            let game_id = p.game_id;
            self.spawn(move || Msg::ModsWiped {
                game_id,
                result: mods::wipe_all_mods_for_target(&target),
            });
        }
    }

    fn adult_confirm_dialog(&mut self, ctx: &egui::Context) {
        let mut choice: Option<bool> = None;
        egui::Modal::new(egui::Id::unique("adult-age-prompt")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(
                RichText::new("Adult Content Confirmation (18+)")
                    .size(18.0)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(8.0);
            ui.label(
                RichText::new("This Nexus Mods collection contains adult content (18+).")
                    .color(theme::TEXT_PRIMARY),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new("Are you over the age of 18?")
                    .size(15.0)
                    .strong()
                    .color(theme::WARN),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Choose Yes to allow adult content for this session, or No to keep it blocked.",
                )
                .small()
                .weak(),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if ui.add(theme::primary_button("Yes")).clicked() {
                    choice = Some(true);
                }
                if ui.button("No").clicked() {
                    choice = Some(false);
                }
            });
        });

        match choice {
            Some(true) => {
                self.adult_confirmed_18 = true;
                if let Some(pending) = self.adult_prompt.take() {
                    match pending {
                        AdultPromptAction::Remote {
                            game_id,
                            domain,
                            slug,
                            revision,
                        } => {
                            self.load_collection_spec(&game_id, domain, slug, revision);
                        }
                        AdultPromptAction::Loaded { game_id, spec } => {
                            self.on_collection_loaded(game_id, spec);
                        }
                    }
                }
            }
            Some(false) => {
                self.adult_confirmed_18 = false;
                self.adult_prompt = None;
                self.set_status("Adult content blocked (requires 18+ confirmation).", true);
            }
            None => {}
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

    // ---------- Nexus Mods & Collections ----------

    fn check_nexus_key(&mut self) {
        let key = self.lib.settings.nexus_api_key.trim().to_string();
        if key.is_empty() || self.nexus_checking {
            return;
        }
        self.nexus_checking = true;
        self.spawn(move || Msg::NexusValidated(nexus::validate_key(&key)));
    }

    fn nexus_is_premium(&self) -> bool {
        matches!(&self.nexus_user, Some(Ok(u)) if u.is_premium)
    }

    fn handle_nxm_uri(&mut self, uri: &str) {
        match nexus::parse_nxm(uri) {
            Ok(NxmLink::Collection {
                domain,
                slug,
                revision,
            }) => {
                if let Some((gid, _)) = self.find_moddable_by_domain(&domain) {
                    self.open_mods(&gid);
                    if let Some(d) = &mut self.mods {
                        d.subtab = ModSubTab::Collections;
                    }
                    self.collection_input = uri.to_string();
                    self.load_collection_spec(&gid, Some(domain), slug, revision);
                } else {
                    self.set_status(
                        format!("No installed moddable game matches '{domain}' for that collection."),
                        true,
                    );
                }
            }
            Ok(NxmLink::ModFile {
                domain,
                mod_id,
                file_id,
                key,
                expires,
            }) => {
                let Some((gid, target)) = self.find_moddable_by_domain(&domain) else {
                    self.set_status(
                        format!("No installed moddable game matches '{domain}' for this Nexus link."),
                        true,
                    );
                    return;
                };
                log::info(format!("Nexus link: {domain} mod #{mod_id}, file #{file_id}"));
                let api_key = self.lib.settings.nexus_api_key.trim().to_string();
                if api_key.is_empty() {
                    // Never open `&nmm=1` URLs or re-launch tabs here, as that causes browser
                    // `nxm://` loops; manual/Slow Download saves directly to `~/Downloads`.
                    self.set_status(
                        "Received nxm:// link — click Manual / Slow Download on Nexus Mods so your browser saves it to ~/Downloads (no API key needed).",
                        false,
                    );
                    return;
                }
                // Check if this matches a pending collection item (to apply its FOMOD preset).
                let matching_col_idx = self.collection.as_ref().and_then(|c| {
                    if c.game_id != gid {
                        return None;
                    }
                    c.spec.mods.iter().position(|m| {
                        matches!(m.source, CollectionSource::Nexus { mod_id: mid, file_id: fid } if mid == mod_id && fid == file_id)
                            || matches!(m.source, CollectionSource::Nexus { mod_id: mid, .. } if mid == mod_id)
                    })
                });
                let dl_dir = self.paths.data.join("downloads/nexus");
                if let Some(idx) = matching_col_idx {
                    let (entry, target, cancel_flag, dl_prog, generation) = {
                        let c = self.collection.as_mut().unwrap();
                        c.statuses[idx] = ColModStatus::Installing;
                        c.dl_progress.0.store(0, Ordering::Relaxed);
                        c.dl_progress.1.store(0, Ordering::Relaxed);
                        (
                            c.spec.mods[idx].clone(),
                            c.target.clone(),
                            Arc::clone(&c.cancel_flag),
                            Arc::clone(&c.dl_progress),
                            c.generation,
                        )
                    };
                    self.set_status(format!("Downloading {} from Nexus…", entry.name), false);
                    self.spawn(move || {
                        let nxm_auth = match (&key, &expires) {
                            (Some(k), Some(e)) => Some((k.as_str(), e.as_str())),
                            _ => None,
                        };
                        let res = nexus::resolve_download_url(&domain, mod_id, file_id, nxm_auth, &api_key)
                            .and_then(|u| {
                                let prog = Arc::clone(&dl_prog);
                                nexus::download_archive_cancellable(
                                    &u,
                                    &dl_dir,
                                    &format!("{}-{mod_id}.zip", entry.name),
                                    &cancel_flag,
                                    move |done, total| {
                                        prog.0.store(done, Ordering::Relaxed);
                                        prog.1.store(total, Ordering::Relaxed);
                                    },
                                )
                            })
                            .and_then(|archive| {
                                let out = mods::add_for_target_with_fomod(
                                    &archive,
                                    &target,
                                    &entry.fomod_choices,
                                    Some(&entry.name),
                                );
                                let _ = std::fs::remove_file(&archive);
                                out
                            });
                        Msg::CollectionModDone {
                            generation,
                            idx,
                            result: res,
                        }
                    });
                } else {
                    let label = format!("mod #{mod_id}");
                    self.set_status(format!("Downloading Nexus {label}…"), false);
                    self.spawn(move || {
                        let nxm_auth = match (&key, &expires) {
                            (Some(k), Some(e)) => Some((k.as_str(), e.as_str())),
                            _ => None,
                        };
                        let res = nexus::resolve_download_url(&domain, mod_id, file_id, nxm_auth, &api_key)
                            .and_then(|u| nexus::download_archive(&u, &dl_dir, &format!("nexus-{mod_id}-{file_id}.zip"), |_, _| {}))
                            .and_then(|archive| {
                                let out = mods::add_for_target(&archive, &target);
                                let _ = std::fs::remove_file(&archive);
                                out
                            });
                        Msg::NxmInstalled {
                            game_id: gid,
                            mod_id,
                            label,
                            result: res,
                        }
                    });
                }
            }
            Err(e) => self.set_status(e, true),
        }
    }

    // ---------- mod requirements (dependencies) ----------

    /// Looks up the requirements of `roots` on Nexus (and theirs) in the background.
    fn check_requirements(
        &mut self,
        game_id: &str,
        target: ModTarget,
        roots: Vec<u64>,
        label: String,
        auto: bool,
    ) {
        if roots.is_empty() {
            if !auto {
                self.set_status(
                    "No mods from Nexus found here to check (install them from Nexus links or archives with their Nexus file names).",
                    false,
                );
            }
            return;
        }
        if !self.deps_checking.insert(game_id.to_string()) {
            return;
        }
        let domain = nexus::domain_for(target.game).to_string();
        let api_key = self.lib.settings.nexus_api_key.trim().to_string();
        let gid = game_id.to_string();
        log::info(format!(
            "Checking Nexus requirements of {label} ({} mod(s), {domain})",
            roots.len()
        ));
        self.spawn(move || {
            let installed = mods::installed_nexus_ids(&target);
            let result = nexus::find_missing_requirements(
                &domain,
                target.game,
                &roots,
                &installed,
                &api_key,
                true,
            );
            Msg::DepsChecked {
                game_id: gid,
                label,
                auto,
                result,
            }
        });
    }

    fn on_deps_checked(
        &mut self,
        game_id: String,
        label: String,
        auto: bool,
        result: Result<Vec<MissingDep>, String>,
    ) {
        self.deps_checking.remove(&game_id);
        let Some(target) = self.mod_target(&game_id) else {
            return;
        };
        let mut deps = match result {
            Ok(d) => d,
            Err(e) => {
                self.set_status(format!("Couldn't check requirements of {label}: {e}"), true);
                return;
            }
        };
        // The loader is only missing if the game doesn't have it.
        if target.loader_version().is_some() {
            deps.retain(|d| d.kind != DepKind::Loader);
        }
        // Keep what's already on the open list (and installed since) out of a new one.
        if let Some(p) = &self.deps_prompt
            && p.game_id == game_id
        {
            deps.retain(|d| d.mod_id.is_none_or(|id| !p.done.contains(&id)));
        }
        for d in &deps {
            log::warn(format!(
                "Missing requirement: {} [{}] (required by {}){}",
                d.name,
                match d.kind {
                    DepKind::Nexus => format!("Nexus mod #{}", d.mod_id.unwrap_or(0)),
                    DepKind::Loader => "mod loader".into(),
                    DepKind::External => "external".into(),
                    DepKind::Removed => format!("removed from Nexus, mod #{}", d.mod_id.unwrap_or(0)),
                },
                d.required_by,
                if d.url.is_empty() { String::new() } else { format!(" {}", d.url) }
            ));
        }
        if deps.is_empty() {
            log::info(format!("All requirements of {label} are installed."));
            if !auto {
                self.set_status(format!("All requirements of {label} are installed."), false);
            }
            return;
        }

        let api_key = self.lib.settings.nexus_api_key.trim().to_string();
        let nexus_deps: Vec<MissingDep> = deps
            .iter()
            .filter(|d| d.kind == DepKind::Nexus && d.mod_id.is_some())
            .cloned()
            .collect();
        let premium = self.nexus_is_premium() && !api_key.is_empty();

        if premium && !nexus_deps.is_empty() && !self.deps_downloading.contains(&game_id) {
            // Premium: download every Nexus requirement straight away.
            self.set_status(
                format!(
                    "{label} needs {} more mod(s) — downloading them with your Premium key…",
                    nexus_deps.len()
                ),
                false,
            );
            self.premium_download(&game_id, target.clone(), nexus_deps.clone(), label.clone());
        } else if !nexus_deps.is_empty() {
            self.set_status(
                format!(
                    "{label} needs {} more mod(s). They're listed so you can download them for free.",
                    nexus_deps.len()
                ),
                false,
            );
        }

        // List what the user still has to get. Premium: only loader/external ones.
        let listed: Vec<MissingDep> = deps
            .into_iter()
            .filter(|d| !(premium && d.kind == DepKind::Nexus))
            .collect();
        if listed.is_empty() {
            return;
        }
        match &mut self.deps_prompt {
            Some(p) if p.game_id == game_id => {
                for d in listed {
                    let dup = p.deps.iter().any(|e| {
                        e.kind == d.kind && e.name == d.name && e.mod_id == d.mod_id
                    });
                    if !dup {
                        p.deps.push(d);
                    }
                }
                if !p.label.contains(&label) {
                    p.label = format!("{}, {label}", p.label);
                }
            }
            _ => {
                self.deps_prompt = Some(DepsPrompt {
                    game_id,
                    target,
                    label,
                    deps: listed,
                    done: HashSet::new(),
                    installing: HashSet::new(),
                    opened: HashSet::new(),
                    last_scan: Instant::now(),
                });
            }
        }
    }

    fn mark_dep_done(&mut self, game_id: &str, mod_id: u64) {
        if let Some(p) = &mut self.deps_prompt
            && p.game_id == game_id
        {
            p.done.insert(mod_id);
        }
    }

    /// Installs requirements the user downloaded by hand once they show up in ~/Downloads.
    fn scan_downloads_for_deps(&mut self) {
        let downloads = self.paths.downloads();
        let Some(p) = &mut self.deps_prompt else { return };
        if p.last_scan.elapsed() < Duration::from_millis(1500) {
            return;
        }
        p.last_scan = Instant::now();
        let pending: Vec<u64> = p
            .deps
            .iter()
            .filter(|d| d.kind == DepKind::Nexus)
            .filter_map(|d| d.mod_id)
            .filter(|id| !p.done.contains(id) && !p.installing.contains(id))
            .collect();
        let mut jobs = Vec::new();
        for id in pending {
            if let Some(nexus::DownloadPresence::Finished(path)) =
                nexus::check_mod_download_state(&downloads, Some(id), None)
            {
                p.installing.insert(id);
                jobs.push((id, path));
            }
        }
        let (gid, target) = (p.game_id.clone(), p.target.clone());
        for (id, path) in jobs {
            log::info(format!(
                "Found requirement mod #{id} in Downloads: {}",
                path.display()
            ));
            let (gid, target) = (gid.clone(), target.clone());
            self.spawn(move || {
                let result = mods::add_for_target(&path, &target);
                if result.is_ok() {
                    mods::record_installed_nexus_id(&target, id);
                }
                Msg::DepFromDownloads {
                    game_id: gid,
                    mod_id: id,
                    result,
                }
            });
        }
    }

    fn deps_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = &self.deps_prompt else { return };
        let premium = self.nexus_is_premium() && !self.lib.settings.nexus_api_key.trim().is_empty();
        let downloading = self.deps_downloading.contains(&p.game_id);
        enum A {
            Open(String, Option<u64>),
            OpenAll,
            PremiumAll,
            Loader,
            Recheck,
            Close,
        }
        let mut act: Option<A> = None;
        let mut open = true;
        let remaining = p
            .deps
            .iter()
            .filter(|d| d.kind != DepKind::Removed)
            .filter(|d| d.mod_id.is_none_or(|id| !p.done.contains(&id)))
            .count();
        egui::Window::new("Missing requirements")
            .id(egui::Id::unique("deps-prompt"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!("{} needs these to work:", p.label))
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(4.0);
                if remaining == 0 {
                    ui.label(RichText::new("✔ Everything on this list is installed.").color(OK));
                } else if premium {
                    ui.label(
                        RichText::new("Your Premium key downloads Nexus requirements by itself; the ones below have to come from elsewhere.")
                            .small()
                            .weak(),
                    );
                } else {
                    ui.label(
                        RichText::new("Free account: open each mod, then click Manual Download (or Mod Manager Download). Files that land in ~/Downloads are installed automatically and ticked off here.")
                            .small()
                            .weak(),
                    );
                }
                ui.add_space(6.0);
                egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                    for d in &p.deps {
                        let done = d.mod_id.is_some_and(|id| p.done.contains(&id));
                        let installing = d.mod_id.is_some_and(|id| p.installing.contains(&id));
                        egui::Frame::NONE
                            .fill(theme::BG_SURFACE)
                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            let name = RichText::new(&d.name).strong();
                                            ui.label(if done { name.color(OK) } else { name });
                                            let (tag, color) = match d.kind {
                                                DepKind::Nexus => ("Nexus", ACCENT),
                                                DepKind::Loader => ("Mod loader", theme::WARN),
                                                DepKind::External => ("External", theme::TEXT_MUTED),
                                                DepKind::Removed => ("Removed", ERROR),
                                            };
                                            theme::badge(ui, tag, color);
                                        });
                                        ui.label(
                                            RichText::new(format!("Required by {}", d.required_by))
                                                .small()
                                                .weak(),
                                        );
                                        if !d.notes.is_empty() {
                                            ui.label(RichText::new(&d.notes).small());
                                        }
                                    });
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if done {
                                            ui.label(RichText::new("✔ Installed").color(OK));
                                        } else if installing {
                                            ui.spinner();
                                            ui.label("Installing…");
                                        } else {
                                            match d.kind {
                                                DepKind::Nexus => {
                                                    let opened = d.mod_id.is_some_and(|id| p.opened.contains(&id));
                                                    let txt = if opened { "Open again" } else { "Open on Nexus" };
                                                    if ui.button(txt).clicked() {
                                                        act = Some(A::Open(d.url.clone(), d.mod_id));
                                                    }
                                                }
                                                DepKind::Loader => {
                                                    if ui.button("Install in Mods tab").clicked() {
                                                        act = Some(A::Loader);
                                                    }
                                                }
                                                DepKind::External => {
                                                    if !d.url.is_empty() && ui.button("Open link").clicked() {
                                                        act = Some(A::Open(d.url.clone(), None));
                                                    }
                                                }
                                                DepKind::Removed => {
                                                    ui.label(RichText::new("Unavailable").weak());
                                                }
                                            }
                                        }
                                    });
                                });
                            });
                        ui.add_space(4.0);
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let nexus_left = p.deps.iter().any(|d| {
                        d.kind == DepKind::Nexus && d.mod_id.is_some_and(|id| !p.done.contains(&id))
                    });
                    if nexus_left {
                        if premium {
                            if ui
                                .add_enabled(!downloading, theme::primary_button("Download all (Premium)"))
                                .clicked()
                            {
                                act = Some(A::PremiumAll);
                            }
                        } else if ui.add(theme::primary_button("Open all on Nexus")).clicked() {
                            act = Some(A::OpenAll);
                        }
                    }
                    if downloading {
                        ui.spinner();
                        ui.label("Downloading…");
                    }
                    if ui.button("Check again").clicked() {
                        act = Some(A::Recheck);
                    }
                    if ui.button("Close").clicked() {
                        act = Some(A::Close);
                    }
                });
            });
        if !open {
            act = Some(A::Close);
        }
        match act {
            Some(A::Open(url, id)) => {
                if let (Some(id), Some(p)) = (id, &mut self.deps_prompt) {
                    p.opened.insert(id);
                }
                log::info(format!("Opening {url}"));
                launch::open_path(Path::new(&url));
            }
            Some(A::OpenAll) => {
                if let Some(p) = &mut self.deps_prompt {
                    let urls: Vec<(u64, String)> = p
                        .deps
                        .iter()
                        .filter(|d| d.kind == DepKind::Nexus)
                        .filter_map(|d| d.mod_id.map(|id| (id, d.url.clone())))
                        .filter(|(id, _)| !p.done.contains(id))
                        .collect();
                    for (id, url) in urls {
                        p.opened.insert(id);
                        log::info(format!("Opening {url}"));
                        launch::open_path(Path::new(&url));
                    }
                }
            }
            Some(A::PremiumAll) => {
                if let Some(p) = &self.deps_prompt {
                    let (gid, target, label) = (p.game_id.clone(), p.target.clone(), p.label.clone());
                    let deps: Vec<MissingDep> = p
                        .deps
                        .iter()
                        .filter(|d| d.kind == DepKind::Nexus)
                        .filter(|d| d.mod_id.is_some_and(|id| !p.done.contains(&id)))
                        .cloned()
                        .collect();
                    self.premium_download(&gid, target, deps, label);
                }
            }
            Some(A::Loader) => {
                if let Some(p) = &self.deps_prompt {
                    let gid = p.game_id.clone();
                    self.open_mods(&gid);
                }
            }
            Some(A::Recheck) => {
                if let Some(p) = &self.deps_prompt {
                    let (gid, target) = (p.game_id.clone(), p.target.clone());
                    let ids: Vec<u64> = mods::installed_nexus_ids(&target).into_iter().collect();
                    let label = p.label.clone();
                    self.deps_prompt = None;
                    self.check_requirements(&gid, target, ids, label, false);
                }
            }
            Some(A::Close) => self.deps_prompt = None,
            None => {}
        }
    }

    /// Downloads Nexus requirements with a Premium key, one after another.
    fn premium_download(&mut self, game_id: &str, target: ModTarget, deps: Vec<MissingDep>, label: String) {
        if deps.is_empty() || !self.deps_downloading.insert(game_id.to_string()) {
            return;
        }
        let api_key = self.lib.settings.nexus_api_key.trim().to_string();
        let domain = nexus::domain_for(target.game).to_string();
        let dl_dir = self.paths.data.join("downloads/nexus");
        let gid = game_id.to_string();
        self.spawn(move || {
            let results = deps
                .into_iter()
                .map(|d| {
                    let id = d.mod_id.unwrap_or(0);
                    log::info(format!("Downloading requirement {} (mod #{id})", d.name));
                    let r = nexus::download_and_install_requirement(&domain, id, &target, &dl_dir, &api_key);
                    match &r {
                        Ok(n) => log::info(format!("Installed requirement {}: {}", d.name, n.join(", "))),
                        Err(e) => log::error(format!("Requirement {} failed: {e}", d.name)),
                    }
                    (d, r)
                })
                .collect();
            Msg::DepsInstalled {
                game_id: gid,
                label,
                results,
            }
        });
    }

    fn on_deps_installed(
        &mut self,
        game_id: String,
        label: String,
        results: Vec<(MissingDep, Result<Vec<String>, String>)>,
    ) {
        self.deps_downloading.remove(&game_id);
        let mut ok = 0;
        let mut failed: Vec<MissingDep> = Vec::new();
        for (mut d, r) in results {
            match r {
                Ok(_) => {
                    ok += 1;
                    if let Some(id) = d.mod_id {
                        self.mark_dep_done(&game_id, id);
                    }
                }
                Err(e) => {
                    // Errors were logged as they happened; keep the reason on the list.
                    d.notes = if d.notes.is_empty() {
                        format!("Download failed: {e}")
                    } else {
                        format!("Download failed: {e}\n{}", d.notes)
                    };
                    failed.push(d);
                }
            }
        }
        if failed.is_empty() {
            self.status = Some((format!("Installed {ok} requirement(s) of {label}."), false, Instant::now()));
            log::info(format!("Installed {ok} requirement(s) of {label}."));
        } else {
            let n = failed.len();
            let target = self.mod_target(&game_id);
            match &mut self.deps_prompt {
                Some(p) if p.game_id == game_id => {
                    for d in failed {
                        if let Some(e) = p.deps.iter_mut().find(|e| e.mod_id == d.mod_id && e.kind == d.kind) {
                            e.notes = d.notes;
                        } else {
                            p.deps.push(d);
                        }
                    }
                }
                _ => {
                    if let Some(target) = target {
                        self.deps_prompt = Some(DepsPrompt {
                            game_id: game_id.clone(),
                            target,
                            label: label.clone(),
                            deps: failed,
                            done: HashSet::new(),
                            installing: HashSet::new(),
                            opened: HashSet::new(),
                            last_scan: Instant::now(),
                        });
                    }
                }
            }
            // Shown in the status bar only: each failure is already in the Log.
            self.status = Some((
                format!("Installed {ok} requirement(s); {n} couldn't be downloaded — they're listed in the Missing requirements window."),
                true,
                Instant::now(),
            ));
        }
        if self.mods.as_ref().is_some_and(|d| d.id == game_id) {
            self.refresh_mods();
        }
    }

    // ---------- Log console ----------

    fn toggle_console(&mut self) {
        self.console_open = !self.console_open;
        if self.console_open {
            self.console_seen_errors = log::counts().1;
        }
    }

    fn console_panel(&mut self, ui: &mut egui::Ui) {
        self.console_seen_errors = log::counts().1;
        let mut close = false;
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").strong().color(theme::TEXT_PRIMARY));
            ui.add(
                egui::TextEdit::singleline(&mut self.console_filter)
                    .hint_text("Filter…")
                    .desired_width(200.0),
            );
            ui.checkbox(&mut self.console_errors_only, "Warnings & errors only");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("✕").on_hover_text("Hide the log (F12)").clicked() {
                    close = true;
                }
                if ui.button("Clear").clicked() {
                    log::clear();
                }
                if ui.button("Copy").clicked() {
                    ui.ctx().copy_text(log::as_text());
                }
                if let Some(path) = log::file_path()
                    && ui
                        .button("Open log file")
                        .on_hover_text(path.display().to_string())
                        .clicked()
                {
                    launch::open_path(&path);
                }
            });
        });
        ui.separator();
        let filter = self.console_filter.to_lowercase();
        let lines: Vec<log::Line> = log::snapshot()
            .into_iter()
            .filter(|l| !self.console_errors_only || l.level != log::Level::Info)
            .filter(|l| filter.is_empty() || l.text.to_lowercase().contains(&filter))
            .collect();
        let row_h = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show_rows(ui, row_h, lines.len(), |ui, range| {
                for l in &lines[range] {
                    let color = match l.level {
                        log::Level::Info => theme::TEXT_PRIMARY,
                        log::Level::Warn => theme::WARN,
                        log::Level::Error => ERROR,
                    };
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.label(RichText::new(l.stamp()).monospace().color(theme::TEXT_MUTED));
                        ui.label(RichText::new(format!("{:<5}", l.level.tag())).monospace().color(color));
                        ui.add(egui::Label::new(RichText::new(&l.text).monospace().color(color)).wrap());
                    });
                }
            });
        if close {
            self.console_open = false;
        }
    }

    fn find_moddable_by_domain(&mut self, domain: &str) -> Option<(String, ModTarget)> {
        if let Some(d) = &self.mods
            && nexus::matches_domain(d.target.game, domain)
        {
            return Some((d.id.clone(), d.target.clone()));
        }
        let ids: Vec<String> = self.moddable_games().into_iter().map(|(id, _)| id).collect();
        for id in ids {
            if let Some(target) = self.mod_target(&id)
                && nexus::matches_domain(target.game, domain)
            {
                return Some((id, target));
            }
        }
        None
    }

    fn load_collection_from_input(&mut self, game_id: &str, target: &ModTarget) {
        let raw = self.collection_input.trim().trim_matches(['"', '\'']).to_string();
        if raw.is_empty() {
            self.set_status("Paste a Nexus Collection URL, slug, or pick a collection .7z/.zip.", true);
            return;
        }
        let local_path = PathBuf::from(raw.strip_prefix("file://").unwrap_or(&raw));
        if local_path.is_file() {
            let gid = game_id.to_string();
            let stage = self.paths.data.join("collections").join(&gid);
            self.collection_loading = true;
            self.spawn(move || Msg::CollectionLoaded {
                game_id: gid,
                source: CollectionLoadSource::Archive,
                result: nexus::load_collection_archive(&local_path, &stage)
                    .map_err(CollectionFetchError::Other),
            });
            return;
        }
        let Some((domain_opt, slug, rev)) = nexus::parse_collection_input(&raw) else {
            self.set_status("Couldn't recognize that Nexus Collection URL or slug.", true);
            return;
        };
        let domain = domain_opt.or_else(|| Some(nexus::domain_for(target.game).to_string()));
        self.load_collection_spec(game_id, domain, slug, rev);
    }

    fn load_collection_spec(
        &mut self,
        game_id: &str,
        domain: Option<String>,
        slug: String,
        revision: Option<u32>,
    ) {
        if self.collection_loading {
            return;
        }
        let gid = game_id.to_string();
        let api_key = self.lib.settings.nexus_api_key.trim().to_string();
        let stage = self.paths.data.join("collections").join(&gid);
        let allow_adult = self.adult_confirmed_18;
        let slug_clone = slug.clone();
        let domain_clone = domain.clone();
        self.collection_loading = true;
        self.set_status(format!("Loading collection '{slug}'…"), false);
        self.spawn(move || Msg::CollectionLoaded {
            game_id: gid,
            source: CollectionLoadSource::Remote {
                domain: domain_clone.clone(),
                slug: slug_clone.clone(),
                revision,
            },
            result: nexus::fetch_collection_from_nexus(
                &slug_clone,
                revision,
                domain_clone.as_deref(),
                &api_key,
                &stage,
                allow_adult,
            ),
        });
    }

    fn pick_collection_archive(&self) {
        let start = self.paths.downloads();
        self.spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_directory(start)
                .set_title("Choose Nexus Collection .7z or .zip")
                .add_filter("Collections", &["7z", "zip"])
                .pick_file();
            Msg::PickedCollectionArchive(picked)
        });
    }

    fn pick_collection_mod_archive(&self, idx: usize, name: &str) {
        let start = self.paths.downloads();
        let title = format!("Choose archive for {name}");
        self.spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_directory(start)
                .set_title(title)
                .add_filter("Mods", &["zip", "7z", "rar"])
                .pick_file();
            Msg::PickedCollectionModArchive(idx, picked)
        });
    }

    fn on_collection_loaded(&mut self, gid: String, spec: CollectionSpec) {
        let Some(target) = self.mod_target(&gid) else {
            return;
        };
        if !spec.domain.is_empty() && !nexus::matches_domain(target.game, &spec.domain) {
            self.set_status(
                format!(
                    "Collection '{}' is for '{}', not {}.",
                    spec.name,
                    spec.domain,
                    target.game.edition_label()
                ),
                true,
            );
            return;
        }
        let installed: HashSet<String> = mods::list_for_target(&target)
            .into_iter()
            .map(|m| normalize(&m.name))
            .collect();
        let installed_ids = mods::installed_nexus_ids(&target);
        let statuses: Vec<ColModStatus> = spec
            .mods
            .iter()
            .map(|m| {
                let name_hit = installed.contains(&normalize(&m.name));
                let archive_hit = m
                    .archive_name
                    .as_deref()
                    .and_then(|a| Path::new(a).file_stem())
                    .and_then(|s| s.to_str())
                    .is_some_and(|stem| installed.contains(&normalize(stem)));
                let id_hit = matches!(
                    m.source,
                    CollectionSource::Nexus { mod_id, .. } if installed_ids.contains(&mod_id)
                );
                if name_hit || archive_hit || id_hit {
                    ColModStatus::Installed
                } else {
                    ColModStatus::Pending
                }
            })
            .collect();
        let total = statuses.len();
        let already = statuses
            .iter()
            .filter(|s| **s == ColModStatus::Installed)
            .count();
        self.collection = Some(CollectionState {
            game_id: gid,
            target,
            spec,
            statuses,
            include_optional: false,
            auto_open_next: true,
            queue_running: false,
            waiting_idx: None,
            waiting_opened_at: None,
            waiting_known_temp: HashSet::new(),
            opened_in_browser: HashSet::new(),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            dl_progress: Arc::new((AtomicU64::new(0), AtomicU64::new(0))),
            generation: 1,
            last_scan: Instant::now() - Duration::from_secs(5),
        });
        self.set_status(
            format!("Collection loaded ({total} mods, {already} already installed)."),
            false,
        );
        self.scan_downloads_for_collection(false);
    }

    /// Scans `~/Downloads` across all pending/waiting/downloading collection entries:
    /// - Marks finished archives as `ReadyToInstall` so they are never opened in a browser.
    /// - When `waiting_idx` starts downloading in `~/Downloads` (`.part`/`.crdownload` or new
    ///   file), hands it off to `Downloading` and immediately opens the next pending link.
    /// - Installs `ReadyToInstall` / bundled / direct entries serially one at a time.
    fn scan_downloads_for_collection(&mut self, from_queue: bool) {
        let downloads_dir = self.paths.downloads();
        {
            let Some(c) = self.collection.as_mut() else {
                return;
            };
            c.last_scan = Instant::now();
            let include_opt = c.include_optional;

            for idx in 0..c.spec.mods.len() {
                if !matches!(
                    c.statuses[idx],
                    ColModStatus::Pending | ColModStatus::WaitingBrowser | ColModStatus::Downloading
                ) {
                    continue;
                }
                let entry = &c.spec.mods[idx];
                if entry.optional
                    && !include_opt
                    && c.statuses[idx] == ColModStatus::Pending
                {
                    continue;
                }
                if let Some(local) = &entry.local_bundle_path
                    && local.exists()
                {
                    c.statuses[idx] = ColModStatus::ReadyToInstall(local.clone());
                    if c.waiting_idx == Some(idx) {
                        c.waiting_idx = None;
                    }
                    continue;
                }
                if let CollectionSource::Nexus { mod_id, .. } = &entry.source {
                    match nexus::check_mod_download_state(
                        &downloads_dir,
                        Some(*mod_id),
                        entry.archive_name.as_deref(),
                    ) {
                        Some(nexus::DownloadPresence::Finished(p)) => {
                            c.statuses[idx] = ColModStatus::ReadyToInstall(p);
                            if c.waiting_idx == Some(idx) {
                                c.waiting_idx = None;
                            }
                        }
                        Some(nexus::DownloadPresence::InProgress(p)) => {
                            c.statuses[idx] = ColModStatus::Downloading;
                            c.waiting_known_temp.insert(p);
                            if c.waiting_idx == Some(idx) {
                                c.waiting_idx = None;
                            }
                        }
                        None => {}
                    }
                }
            }

            // Fallback handoff detection for Chrome `Unconfirmed *.crdownload` temporary files.
            if let Some(wi) = c.waiting_idx {
                if c.statuses.get(wi) == Some(&ColModStatus::WaitingBrowser) {
                    let since = c
                        .waiting_opened_at
                        .unwrap_or_else(std::time::SystemTime::now);
                    if let Some(new_tmp) = nexus::find_new_in_progress_download(
                        &downloads_dir,
                        &c.waiting_known_temp,
                        since,
                    ) {
                        c.waiting_known_temp.insert(new_tmp);
                        c.statuses[wi] = ColModStatus::Downloading;
                        c.waiting_idx = None;
                    }
                } else {
                    c.waiting_idx = None;
                }
            }
        }

        let is_premium = self.nexus_is_premium();
        // Install at most one finished archive at a time so staging & plugins.txt stay serial.
        let (install_job, auto_direct, advance_browser) = {
            let Some(c) = self.collection.as_ref() else {
                return;
            };
            let any_installing = c
                .statuses
                .iter()
                .any(|s| *s == ColModStatus::Installing);
            let mut job: Option<(usize, PathBuf)> = None;
            let mut direct: Option<usize> = None;
            if !any_installing {
                for (idx, st) in c.statuses.iter().enumerate() {
                    let entry = &c.spec.mods[idx];
                    if entry.optional && !c.include_optional && *st == ColModStatus::Pending {
                        continue;
                    }
                    match st {
                        ColModStatus::ReadyToInstall(p) => {
                            job = Some((idx, p.clone()));
                            break;
                        }
                        ColModStatus::Pending
                            if matches!(entry.source, CollectionSource::Direct { .. }) =>
                        {
                            direct = Some(idx);
                            break;
                        }
                        _ => {}
                    }
                }
            }
            let can_advance = if is_premium {
                !any_installing && job.is_none() && direct.is_none()
            } else {
                true
            };
            let advance = from_queue
                && can_advance
                && c.queue_running
                && c.auto_open_next
                && c.waiting_idx.is_none();
            (job, direct, advance)
        };

        if let Some((idx, archive_path)) = install_job {
            self.install_collection_entry_from_path(idx, archive_path);
        } else if let Some(idx) = auto_direct {
            self.install_collection_entry_direct_or_premium(idx);
        }

        if advance_browser {
            self.open_next_collection_mod_in_browser();
        }
    }

    fn install_collection_entry_from_path(&mut self, idx: usize, archive_path: PathBuf) {
        let Some(c) = self.collection.as_mut() else {
            return;
        };
        if idx >= c.spec.mods.len() {
            return;
        }
        c.statuses[idx] = ColModStatus::Installing;
        c.dl_progress.0.store(0, Ordering::Relaxed);
        c.dl_progress.1.store(0, Ordering::Relaxed);
        if c.waiting_idx == Some(idx) {
            c.waiting_idx = None;
        }
        let generation = c.generation;
        let entry = c.spec.mods[idx].clone();
        let target = c.target.clone();
        self.set_status(format!("Installing {}…", entry.name), false);
        self.spawn(move || {
            let res = mods::add_for_target_with_fomod(
                &archive_path,
                &target,
                &entry.fomod_choices,
                Some(&entry.name),
            );
            Msg::CollectionModDone {
                generation,
                idx,
                result: res,
            }
        });
    }

    fn install_collection_entry_direct_or_premium(&mut self, idx: usize) {
        let api_key = self.lib.settings.nexus_api_key.trim().to_string();
        let dl_dir = self.paths.data.join("downloads/collections");
        let Some(c) = self.collection.as_mut() else {
            return;
        };
        if idx >= c.spec.mods.len() {
            return;
        }
        if c.cancel_flag.load(Ordering::Relaxed) {
            c.cancel_flag = Arc::new(AtomicBool::new(false));
        }
        c.statuses[idx] = ColModStatus::Installing;
        c.dl_progress.0.store(0, Ordering::Relaxed);
        c.dl_progress.1.store(0, Ordering::Relaxed);
        let cancel_flag = Arc::clone(&c.cancel_flag);
        let dl_prog = Arc::clone(&c.dl_progress);
        let generation = c.generation;
        let entry = c.spec.mods[idx].clone();
        let target = c.target.clone();
        self.set_status(format!("Downloading {}…", entry.name), false);

        self.spawn(move || {
            let res = match &entry.source {
                CollectionSource::Direct { url } => {
                    let prog = Arc::clone(&dl_prog);
                    nexus::download_archive_cancellable(
                        url,
                        &dl_dir,
                        &format!("{}.zip", entry.name),
                        &cancel_flag,
                        move |done, total| {
                            prog.0.store(done, Ordering::Relaxed);
                            prog.1.store(total, Ordering::Relaxed);
                        },
                    )
                    .and_then(|p| {
                        let r = mods::add_for_target_with_fomod(
                            &p,
                            &target,
                            &entry.fomod_choices,
                            Some(&entry.name),
                        );
                        let _ = std::fs::remove_file(&p);
                        r
                    })
                }
                CollectionSource::Nexus { mod_id, file_id } => {
                    nexus::resolve_download_url(&entry.domain, *mod_id, *file_id, None, &api_key)
                        .and_then(|u| {
                            let prog = Arc::clone(&dl_prog);
                            nexus::download_archive_cancellable(
                                &u,
                                &dl_dir,
                                &format!("{}-{mod_id}.zip", entry.name),
                                &cancel_flag,
                                move |done, total| {
                                    prog.0.store(done, Ordering::Relaxed);
                                    prog.1.store(total, Ordering::Relaxed);
                                },
                            )
                        })
                        .and_then(|p| {
                            let r = mods::add_for_target_with_fomod(
                                &p,
                                &target,
                                &entry.fomod_choices,
                                Some(&entry.name),
                            );
                            let _ = std::fs::remove_file(&p);
                            r
                        })
                }
                CollectionSource::Bundle { .. } => entry
                    .local_bundle_path
                    .as_ref()
                    .ok_or_else(|| "Bundled mod folder missing from collection archive.".to_string())
                    .and_then(|p| {
                        mods::add_for_target_with_fomod(
                            p,
                            &target,
                            &entry.fomod_choices,
                            Some(&entry.name),
                        )
                    }),
                CollectionSource::Manual { url } => Err(format!(
                    "Manual download required{}",
                    url.as_deref()
                        .map(|u| format!(": {u}"))
                        .unwrap_or_default()
                )),
            };
            Msg::CollectionModDone {
                generation,
                idx,
                result: res,
            }
        });
    }

    fn open_collection_mod_in_browser(&mut self, idx: usize) {
        let downloads_dir = self.paths.downloads();
        let known_temps = nexus::list_in_progress_downloads(&downloads_dir);
        let Some(c) = self.collection.as_mut() else {
            return;
        };
        if idx >= c.spec.mods.len() {
            return;
        }
        if let Some(prev) = c.waiting_idx
            && prev != idx
            && c.statuses.get(prev) == Some(&ColModStatus::WaitingBrowser)
        {
            c.statuses[prev] = ColModStatus::Pending;
        }
        c.opened_in_browser.insert(idx);
        let entry_name = c.spec.mods[idx].name.clone();
        let url = match &c.spec.mods[idx].source {
            CollectionSource::Nexus { mod_id, file_id } => Some(nexus::nexus_mod_file_url(
                &c.spec.mods[idx].domain,
                *mod_id,
                *file_id,
            )),
            CollectionSource::Manual { url } => url.clone(),
            _ => None,
        };
        if let Some(u) = url {
            c.statuses[idx] = ColModStatus::WaitingBrowser;
            c.waiting_idx = Some(idx);
            c.waiting_opened_at = Some(std::time::SystemTime::now());
            c.waiting_known_temp = known_temps;
            launch::open_path(Path::new(&u));
            self.set_status(
                format!(
                    "Opened {entry_name} on Nexus — click Slow Download; once started, SimpleGamesLinux hands off the download and opens the next mod.",
                ),
                false,
            );
        } else {
            let queue_running = c.queue_running;
            let queue_auto = queue_running && c.auto_open_next;
            c.waiting_idx = None;
            if queue_running {
                c.statuses[idx] = ColModStatus::Skipped;
                log::warn(format!(
                    "Collection: skipped {entry_name} (manual download URL missing)"
                ));
                self.set_status(
                    format!("Skipped {entry_name}: manual download URL missing."),
                    true,
                );
            } else {
                c.statuses[idx] = ColModStatus::Failed("Manual download URL missing".into());
                self.set_status(format!("{entry_name}: manual download required (no URL)."), true);
            }
            if queue_auto {
                self.open_next_collection_mod_in_browser();
            }
        }
    }

    fn next_pending_collection_idx(&self) -> Option<usize> {
        let c = self.collection.as_ref()?;
        (0..c.spec.mods.len()).find(|&i| {
            c.statuses[i] == ColModStatus::Pending
                && !c.opened_in_browser.contains(&i)
                && (!c.spec.mods[i].optional || c.include_optional)
        })
    }

    fn open_next_collection_mod_in_browser(&mut self) {
        let Some(next_idx) = self.next_pending_collection_idx() else {
            let active_remaining = self.collection.as_ref().is_some_and(|c| {
                c.statuses.iter().any(|s| {
                    matches!(
                        s,
                        ColModStatus::Downloading
                            | ColModStatus::ReadyToInstall(_)
                            | ColModStatus::Installing
                    )
                })
            });
            if let Some(c) = &mut self.collection {
                c.waiting_idx = None;
                if !active_remaining {
                    c.queue_running = false;
                }
            }
            self.set_status(
                if active_remaining {
                    "All remaining mods are downloading or installing automatically…"
                } else {
                    "Collection queue finished!"
                },
                false,
            );
            return;
        };
        let entry = self.collection.as_ref().unwrap().spec.mods[next_idx].clone();
        match &entry.source {
            CollectionSource::Direct { .. } | CollectionSource::Bundle { .. } => {
                self.install_collection_entry_direct_or_premium(next_idx);
            }
            CollectionSource::Nexus { .. } if self.nexus_is_premium() => {
                self.install_collection_entry_direct_or_premium(next_idx);
            }
            _ => {
                self.open_collection_mod_in_browser(next_idx);
            }
        }
    }

    fn cancel_all_collection_downloads(&mut self, close_collection: bool) {
        if let Some(c) = &mut self.collection {
            c.cancel_flag.store(true, Ordering::Relaxed);
            c.generation += 1;
            c.cancel_flag = Arc::new(AtomicBool::new(false));
            c.dl_progress.0.store(0, Ordering::Relaxed);
            c.dl_progress.1.store(0, Ordering::Relaxed);
            c.queue_running = false;
            c.waiting_idx = None;
            c.waiting_opened_at = None;
            c.waiting_known_temp.clear();
            c.opened_in_browser.clear();
            for st in &mut c.statuses {
                if matches!(
                    st,
                    ColModStatus::WaitingBrowser
                        | ColModStatus::Downloading
                        | ColModStatus::ReadyToInstall(_)
                        | ColModStatus::Installing
                        | ColModStatus::Failed(_)
                ) {
                    *st = ColModStatus::Pending;
                }
            }
        }
        if close_collection {
            self.collection = None;
            self.set_status("Closed collection and canceled active downloads.", false);
        } else {
            self.set_status("Canceled all active collection downloads.", false);
        }
    }

    fn on_collection_mod_done(
        &mut self,
        generation: u64,
        idx: usize,
        result: Result<Vec<String>, String>,
    ) {
        let Some(c) = self.collection.as_mut() else {
            return;
        };
        if c.generation != generation {
            if result.is_ok() && self.mods.as_ref().is_some_and(|d| d.id == c.game_id) {
                self.refresh_mods();
            }
            return;
        }
        if idx >= c.statuses.len() {
            return;
        }
        c.dl_progress.0.store(0, Ordering::Relaxed);
        c.dl_progress.1.store(0, Ordering::Relaxed);
        let mod_name = c.spec.mods[idx].name.clone();
        let game_id = c.game_id.clone();
        let continue_queue = c.queue_running && c.auto_open_next;
        match result {
            Ok(ref names) => {
                c.statuses[idx] = ColModStatus::Installed;
                if let CollectionSource::Nexus { mod_id, .. } = c.spec.mods[idx].source {
                    mods::record_installed_nexus_id_for(&c.target, mod_id, names);
                }
                self.set_status(format!("Installed {mod_name}."), false);
            }
            Err(e) => {
                if c.queue_running {
                    c.statuses[idx] = ColModStatus::Skipped;
                    log::warn(format!("Collection: skipped {mod_name} ({e})"));
                    self.set_status(format!("Skipped {mod_name}: {e}"), true);
                } else {
                    c.statuses[idx] = ColModStatus::Failed(e.clone());
                    self.set_status(format!("{mod_name}: {e}"), true);
                }
            }
        }
        if self.mods.as_ref().is_some_and(|d| d.id == game_id) {
            self.refresh_mods();
        }
        if continue_queue {
            self.scan_downloads_for_collection(true);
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
            skse_report: None,
            addrlib_ok: None,
            behaviors: None,
            le_animation_mods: Vec::new(),
            skse_plugin_owners: HashMap::new(),
            show_all_plugin_issues: false,
        });
        self.refresh_skyrim_health();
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
        self.refresh_skyrim_health();
    }

    fn refresh_skyrim_health(&mut self) {
        if let Some(d) = &mut self.mods
            && d.target.game.is_skyrim()
        {
            d.skse_report = mods::read_skse_report(&d.target);
            d.addrlib_ok = mods::address_library_ok(&d.target);
            d.behaviors = Some(mods::behavior_state(&d.target));
            d.le_animation_mods = mods::mods_with_32bit_animations(&d.target);
            d.skse_plugin_owners.clear();
            if let Some(report) = &d.skse_report {
                for issue in &report.issues {
                    let owners = mods::mods_owning_skse_plugin(&d.target, &issue.file);
                    d.skse_plugin_owners.insert(issue.file.to_lowercase(), owners);
                }
            }
        }
    }

    /// Runs the animation generator (Pandora / Nemesis / FNIS) in the game's prefix.
    fn run_behavior_generator(&mut self) {
        let Some(d) = &self.mods else { return };
        let (gid, target) = (d.id.clone(), d.target.clone());
        let Some((tool, exe)) = d.behaviors.as_ref().and_then(|b| b.tool.clone()) else {
            return;
        };
        if self.game_running(&gid) {
            self.set_status("Close the game before generating animations.", true);
            return;
        }
        let Some(prefix) = target.prefix.clone() else {
            self.set_status(
                format!("Can't run {}: this game's Wine/Proton prefix wasn't found. Start the game once first.", tool.label()),
                true,
            );
            return;
        };
        let Some(runner) = self.resolve(&RunnerChoice::Auto) else {
            self.set_status(format!("Can't run {}: no Proton or Wine found (Updates tab).", tool.label()), true);
            return;
        };
        let log_path = self.paths.logs.join("behavior-generator.log");
        let before = mods::master_behavior_file(&target)
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok());
        let started = std::time::SystemTime::now();
        match launch::windows_command(&self.env, &exe, &[], &prefix, &runner, &gid)
            .and_then(|c| launch::spawn_logged(c, &log_path))
        {
            Ok(mut child) => {
                self.behaviors_running.insert(gid.clone());
                log::info(format!("Started {} ({}) with {}", tool.label(), exe.display(), runner.label()));
                let how = match tool {
                    mods::BehaviorTool::Nemesis => "tick the patches you want, click Update Engine, then Launch Nemesis Behavior Engine and wait for it to finish",
                    mods::BehaviorTool::Pandora => "click Launch and wait for it to finish",
                    mods::BehaviorTool::Fnis => "tick the patches you want, click Create FNIS Behavior and wait for it to finish",
                };
                self.set_status(format!("{} is open: {how}, then close it.", tool.label()), false);
                self.spawn(move || {
                    let _ = child.wait();
                    launch::wait_for_prefix(&prefix, &runner);
                    let after = mods::master_behavior_file(&target)
                        .and_then(|p| std::fs::metadata(p).ok())
                        .and_then(|m| m.modified().ok());
                    let generated = after.is_some_and(|a| a >= started && Some(a) != before);
                    if generated {
                        mods::record_behaviors_generated(&target);
                    }
                    Msg::BehaviorsDone {
                        game_id: gid,
                        tool: tool.label(),
                        generated,
                    }
                });
            }
            Err(e) => self.set_status(format!("Couldn't start {}: {e}", tool.label()), true),
        }
    }

    /// Gets Address Library for the game's exact version (Premium: downloads it).
    fn fix_address_library(&mut self) {
        let Some(d) = &self.mods else { return };
        let target = d.target.clone();
        let gid = d.id.clone();
        let Some(ver) = target.game_version() else { return };
        let ver = ver.trim_end_matches(".0").to_string();
        let domain = nexus::domain_for(target.game).to_string();
        let api_key = self.lib.settings.nexus_api_key.trim().to_string();
        if self.nexus_is_premium() && !api_key.is_empty() {
            self.set_status(format!("Downloading Address Library for Skyrim {ver}…"), false);
            let dl_dir = self.paths.data.join("downloads/nexus");
            let id = nexus::ADDRESS_LIBRARY_MOD;
            self.spawn(move || {
                let result = nexus::pick_file_named(&domain, id, &ver, &api_key).and_then(|(file_id, name)| {
                    log::info(format!("Address Library: downloading '{name}' (#{file_id})"));
                    let url = nexus::resolve_download_url(&domain, id, file_id, None, &api_key)?;
                    let archive = nexus::download_archive(&url, &dl_dir, &format!("nexus-{id}-{file_id}.zip"), |_, _| {})?;
                    let out = mods::add_for_target_with_fomod(
                        &archive,
                        &target,
                        &[],
                        Some("Address Library for SKSE Plugins"),
                    );
                    let _ = std::fs::remove_file(&archive);
                    if let Ok(ref names) = out {
                        mods::record_installed_nexus_id_for(&target, id, names);
                    }
                    out
                });
                Msg::NxmInstalled {
                    game_id: gid,
                    mod_id: id,
                    label: "Address Library".into(),
                    result,
                }
            });
        } else {
            let url = nexus::mod_files_page(&domain, nexus::ADDRESS_LIBRARY_MOD);
            launch::open_path(Path::new(&url));
            self.set_status(
                format!("Opened Address Library on Nexus: download \"All in One ({ver}.0)\" (Manual or Mod Manager Download), then drop it on the Mods tab."),
                false,
            );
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
                    .set_title("Choose mod .zip, .7z or .rar files")
                    .add_filter("Mods", &["zip", "7z", "rar"])
                    .pick_files()
            };
            Msg::PickedMods(picked.unwrap_or_default())
        });
    }

    fn pick_loader_archive(&self, loader_name: &str) {
        let start = self.paths.downloads();
        let title = format!("Choose {loader_name} .7z, .zip or .rar archive");
        self.spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_directory(start)
                .set_title(title)
                .add_filter("Archives", &["7z", "zip", "rar"])
                .pick_file();
            Msg::PickedLoaderArchive(picked)
        });
    }

    fn install_loader(&mut self, rel: LoaderRelease) {
        let Some(d) = &self.mods else { return };
        if self.loader.progress.is_some() {
            return;
        }
        // Some SKSE builds are only published on Nexus Mods.
        if let Some((domain, mod_id)) = rel.nexus_page() {
            let target = d.target.clone();
            let loader = target.game.loader();
            let api_key = self.lib.settings.nexus_api_key.trim().to_string();
            if self.nexus_is_premium() && !api_key.is_empty() {
                log::info(format!("Downloading {loader} {} from Nexus (Premium)", rel.tag));
                self.loader.progress = Some((0, 0));
                let dl_dir = self.paths.data.join("downloads/nexus");
                let gog = target.is_gog_skyrim();
                self.spawn(move || {
                    let res = nexus::pick_file_by_version(&domain, mod_id, &rel.tag, gog, &api_key)
                        .and_then(|(file_id, name)| {
                            log::info(format!("{loader}: downloading '{name}' (#{file_id})"));
                            nexus::resolve_download_url(&domain, mod_id, file_id, None, &api_key)
                                .and_then(|url| {
                                    nexus::download_archive(&url, &dl_dir, &format!("skse-{}.7z", rel.tag), |_, _| {})
                                })
                        })
                        .and_then(|archive| {
                            let r = mods::install_skse_from_nexus_archive(&archive, &target, &rel.tag);
                            let _ = std::fs::remove_file(&archive);
                            r
                        });
                    Msg::LoaderInstalled(res)
                });
            } else {
                log::info(format!("Opening {} for {loader} {}", rel.url, rel.tag));
                launch::open_path(Path::new(&rel.url));
                self.set_status(
                    format!(
                        "{loader} {} for your game is only on Nexus Mods — opened its page. Download the {} file (Manual or Mod Manager Download), then drop it here or use \"📦 From .7z/.zip…\".",
                        rel.tag,
                        if target.is_gog_skyrim() { "GOG" } else { "Steam" }
                    ),
                    false,
                );
            }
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

        let collection_loading = self.collection_loading;
        let nexus_premium = self.nexus_is_premium();
        let nexus_checking = self.nexus_checking;
        let deps_checking = self.deps_checking.contains(&id);
        let behaviors_running = self.behaviors_running.contains(&id);
        let wiping_mods = self.wiping_mods;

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

        #[derive(Clone, Copy)]
        enum ColUiAction {
            LoadInput,
            PickArchive,
            ScanDownloads,
            StartQueue,
            PauseQueue,
            CancelAll,
            CloseCollection,
            NextInBrowser,
            OpenRow(usize),
            InstallRow(usize),
            PickRowFile(usize),
            SkipRow(usize),
            UnskipOrRetryRow(usize),
            VerifyNexusKey,
            ClearNexusKey,
        }
        let mut col_action: Option<ColUiAction> = None;
        let mut disable_le_mod: Option<PathBuf> = None;
        let mut disable_skse_dll: Option<String> = None;
        let mut turn_off_skse_mods: Option<Vec<ModInfo>> = None;
        let mut nexus_dirty = false;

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

        // Skyrim health closure: rendered at the bottom of the Mods menu.
        let render_game_health = |ui: &mut egui::Ui,
                                  action: &mut Option<&str>,
                                  disable_le_mod: &mut Option<PathBuf>,
                                  disable_skse_dll: &mut Option<String>,
                                  turn_off_skse_mods: &mut Option<Vec<ModInfo>>| {
            if !is_skyrim || d.loader_version.is_none() {
                return;
            }
            let game_ver = d
                .game_version
                .as_deref()
                .map(|v| v.trim_end_matches(".0").to_string())
                .unwrap_or_default();
            let mut problems = 0;
            if d.behaviors.as_ref().is_some_and(|b| b.needs_run) {
                problems += 1;
            }
            if d.addrlib_ok == Some(false) {
                problems += 1;
            }
            let plugin_issues = d.skse_report.as_ref().map(|r| r.issues.len()).unwrap_or(0);
            if plugin_issues > 0 {
                problems += 1;
            }
            problems += d.le_animation_mods.len();
            egui::Frame::NONE
                .fill(theme::BG_SURFACE)
                .stroke(Stroke::new(
                    1.0,
                    if problems > 0 { theme::WARN } else { theme::BORDER_SUBTLE },
                ))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Game health").strong().color(theme::TEXT_PRIMARY));
                        if problems == 0 {
                            theme::badge(ui, "All good", OK);
                        } else {
                            theme::badge(ui, &format!("{problems} to fix"), theme::WARN);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("↻ Recheck").clicked() {
                                *action = Some("health-refresh");
                            }
                        });
                    });
                    ui.add_space(6.0);

                    // 0. Mods made for old Skyrim LE (32-bit animations): the worst offenders.
                    for (folder, name, count) in &d.le_animation_mods {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "⛔ {name} is made for old Skyrim LE: {count} of its animation files are 32-bit, which {edition} can't use (frozen player, T-posing NPCs)."
                                ))
                                .color(ERROR),
                            );
                            if ui
                                .add_enabled(!running, theme::primary_button("Turn off"))
                                .on_hover_text("Turns the mod off and puts back the files it replaced. Then run the animation generator again.")
                                .clicked()
                            {
                                *disable_le_mod = Some(folder.clone());
                            }
                        });
                    }
                    if !d.le_animation_mods.is_empty() {
                        ui.add_space(4.0);
                    }

                    // 1. Animations.
                    if let Some(b) = &d.behaviors {
                        ui.horizontal_wrapped(|ui| {
                            match &b.tool {
                                None => {
                                    ui.label(RichText::new("Animations: no generator installed (only needed for animation mods).").weak());
                                }
                                Some((tool, _)) => {
                                    if behaviors_running {
                                        ui.spinner();
                                        ui.label(format!("{} is open — run it to the end, then close it.", tool.label()));
                                    } else if b.needs_run {
                                        ui.label(
                                            RichText::new(format!(
                                                "⚠ Animations need generating: mods changed since {} last ran here. Without it you can get stuck in place and NPCs T-pose.",
                                                tool.label()
                                            ))
                                            .color(theme::WARN),
                                        );
                                    } else {
                                        let when = b.last_run.map(|t| format!(" ({})", fmt_date(t))).unwrap_or_default();
                                        ui.label(RichText::new(format!("✔ Animations generated with {}{when}", tool.label())).color(OK));
                                    }
                                    if !behaviors_running
                                        && ui
                                            .add_enabled(
                                                !running,
                                                if b.needs_run {
                                                    theme::primary_button(format!("Run {}", tool.label()))
                                                } else {
                                                    egui::Button::new(format!("Run {} again", tool.label()))
                                                },
                                            )
                                            .on_disabled_hover_text("Close the game first")
                                            .clicked()
                                    {
                                        *action = Some("run-behaviors");
                                    }
                                }
                            }
                        });
                        if b.found.len() > 1 {
                            let names: Vec<&str> = b.found.iter().map(|t| t.label()).collect();
                            ui.label(
                                RichText::new(format!(
                                    "Several animation generators are installed ({}). Use only {} — running another afterwards overwrites its output.",
                                    names.join(", "),
                                    b.found[0].label()
                                ))
                                .small()
                                .color(theme::WARN),
                            );
                        }
                        ui.add_space(4.0);
                    }

                    // 2. Address Library.
                    match d.addrlib_ok {
                        Some(false) => {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "⚠ Address Library doesn't cover Skyrim {game_ver}, so most SKSE plugins are switched off."
                                    ))
                                    .color(theme::WARN),
                                );
                                let label = if nexus_premium { "Update Address Library" } else { "Get it from Nexus…" };
                                if ui.add(theme::primary_button(label)).clicked() {
                                    *action = Some("fix-addrlib");
                                }
                            });
                        }
                        Some(true) => {
                            ui.label(RichText::new(format!("✔ Address Library covers Skyrim {game_ver}")).color(OK));
                        }
                        None => {}
                    }
                    ui.add_space(4.0);

                    // 3. SKSE plugins that didn't load.
                    match &d.skse_report {
                        None => {
                            ui.label(RichText::new("SKSE plugins: start the game once with SKSE to check them.").weak());
                        }
                        Some(r) => {
                            let when = r
                                .when
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| fmt_date(d.as_secs()))
                                .unwrap_or_default();
                            let any_owned = r.issues.iter().any(|i| {
                                d.skse_plugin_owners
                                    .get(&i.file.to_lowercase())
                                    .is_some_and(|v| !v.is_empty())
                            });
                            ui.horizontal_wrapped(|ui| {
                                if r.issues.is_empty() && r.resolved_since_run > 0 {
                                    ui.label(
                                        RichText::new(format!(
                                            "✔ {} broken SKSE plugin(s) removed/disabled since last start ({when}); {} loaded.",
                                            r.resolved_since_run,
                                            r.loaded.len()
                                        ))
                                        .color(OK),
                                    );
                                } else if r.issues.is_empty() {
                                    ui.label(
                                        RichText::new(format!("✔ All {} SKSE plugins loaded (game start {when})", r.loaded.len()))
                                            .color(OK),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(format!(
                                            "⚠ {} SKSE plugin(s) didn't load at the last game start ({when}); {} did.",
                                            r.issues.len(),
                                            r.loaded.len()
                                        ))
                                        .color(theme::WARN),
                                    );
                                }
                                if let Some(rt) = &r.runtime {
                                    ui.label(RichText::new(format!("SKSE {rt}")).small().weak());
                                }
                                if !r.issues.is_empty() {
                                    if ui
                                        .add_enabled(!running, theme::primary_button("Disable broken DLLs"))
                                        .on_hover_text("Renames each incompatible .dll in Data/SKSE/Plugins/ to .dll.disabled so the SKSE error popup stops")
                                        .clicked()
                                    {
                                        *action = Some("disable-all-skse-dlls");
                                    }
                                    if any_owned
                                        && ui
                                            .add_enabled(!running, egui::Button::new("Turn off incompatible mods"))
                                            .on_hover_text("Turns off all mods that own incompatible SKSE DLLs")
                                            .clicked()
                                    {
                                        *action = Some("turn-off-all-skse-mods");
                                    }
                                }
                                if ui.small_button("Open SKSE log").clicked() {
                                    *action = Some("open-skse-log");
                                }
                            });
                            let shown = if d.show_all_plugin_issues { r.issues.len() } else { r.issues.len().min(6) };
                            for i in &r.issues[..shown] {
                                let owners = d
                                    .skse_plugin_owners
                                    .get(&i.file.to_lowercase())
                                    .cloned()
                                    .unwrap_or_default();
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(RichText::new(format!("• {}", i.name)).strong());
                                    ui.label(RichText::new(format!("({})", i.file)).small().weak());
                                    if !owners.is_empty() {
                                        let onames: Vec<&str> =
                                            owners.iter().map(|m| m.name.as_str()).collect();
                                        ui.label(
                                            RichText::new(format!("from {}", onames.join(", ")))
                                                .small()
                                                .color(ACCENT),
                                        );
                                    }
                                    ui.label(RichText::new(&i.hint).small());
                                    if !owners.is_empty()
                                        && ui
                                            .add_enabled(!running, egui::Button::new("Turn off").small())
                                            .on_hover_text("Turns off the mod(s) that provide this DLL")
                                            .clicked()
                                    {
                                        *turn_off_skse_mods = Some(owners);
                                    }
                                    if ui
                                        .add_enabled(!running, egui::Button::new("Disable DLL").small())
                                        .on_hover_text("Renames this .dll to .dll.disabled in Data/SKSE/Plugins/")
                                        .clicked()
                                    {
                                        *disable_skse_dll = Some(i.file.clone());
                                    }
                                });
                            }
                            if r.issues.len() > 6 {
                                let txt = if d.show_all_plugin_issues {
                                    "Show fewer".to_string()
                                } else {
                                    format!("Show all {}", r.issues.len())
                                };
                                if ui.small_button(txt).clicked() {
                                    *action = Some("toggle-plugin-issues");
                                }
                            }
                        }
                    }
                });
        };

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
                            let from_nexus = rel.nexus_page().is_some() && !nexus_premium;
                            let label = match &d.loader_version {
                                None if from_nexus => format!("Get {loader} {} from Nexus…", rel.tag),
                                None => format!("Install mod framework ({loader} {})", rel.tag),
                                Some(_) if newer && from_nexus => format!("Get {loader} {} from Nexus…", rel.tag),
                                Some(_) if newer => format!("Update mod framework to {}", rel.tag),
                                Some(_) if from_nexus => format!("Reinstall {loader} {} from Nexus…", rel.tag),
                                Some(_) => "Reinstall mod framework".to_string(),
                            };
                            let resp = if newer {
                                ui.add_enabled(!running, theme::primary_button(label))
                            } else {
                                ui.add_enabled(!running, egui::Button::new(label))
                            };
                            if resp
                                .on_disabled_hover_text("Close the game first")
                                .on_hover_text(if from_nexus {
                                    "This SKSE build is only published on Nexus Mods: opens its page so you can download it for free, then drop the file here"
                                } else if is_skyrim {
                                    "Downloads the SKSE build that matches your game version"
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
                        if ui
                            .add_enabled(!deps_checking, egui::Button::new("Check requirements"))
                            .on_hover_text("Look up on Nexus Mods what your installed mods need and isn't installed yet")
                            .clicked()
                        {
                            *action = Some("check-deps");
                        }
                    }
                    if wiping_mods {
                        ui.spinner();
                        ui.label(RichText::new("Wiping mods…").small().weak());
                    } else if (count > 0 || is_skyrim)
                        && ui
                            .add_enabled(
                                !running && !d.adding,
                                egui::Button::new(RichText::new("🗑 Wipe all…").color(ERROR)),
                            )
                            .on_disabled_hover_text("Close the game first")
                            .on_hover_text("Remove all installed mods and leftover files to start from scratch")
                            .clicked()
                    {
                        *action = Some("wipe-all");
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
                    "Drop Skyrim .zip / .7z / .rar mods or folders".to_string()
                } else {
                    "Drop Stardew .zip / .7z / .rar mods or folders".to_string()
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

        // Right column: spacious full-height Installed Mods list, Plugins (Skyrim), and Collections.
        let render_right_list = |ui: &mut egui::Ui,
                                 list_max_h: f32,
                                 mod_search: &mut String,
                                 subtab: &mut ModSubTab,
                                 toggle: &mut Option<(ModInfo, bool)>,
                                 remove_mod: &mut Option<ModInfo>,
                                 confirm_remove: &mut Option<PathBuf>,
                                 plugin_toggle: &mut Option<(String, bool)>,
                                 plugin_move: &mut Option<(String, isize)>,
                                 collection_input: &mut String,
                                 collection: &mut Option<CollectionState>,
                                 nexus_api_key: &mut String,
                                 nexus_key_visible: &mut bool,
                                 nexus_user: &mut Option<Result<NexusUser, String>>,
                                 nexus_dirty: &mut bool,
                                 col_action: &mut Option<ColUiAction>| {
            let count = d.mods.len();
            let on = d.mods.iter().filter(|m| m.enabled).count();
            let p_on = d.plugins.iter().filter(|p| p.enabled).count();
            let p_total = d.plugins.len();

            if !is_skyrim && *subtab == ModSubTab::Plugins {
                *subtab = ModSubTab::Mods;
            }

            egui::Frame::NONE
                .fill(theme::BG_SURFACE)
                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if ui.available_height().is_finite() {
                        ui.set_min_height(ui.available_height());
                    }

                    ui.horizontal(|ui| {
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
                        if is_skyrim
                            && theme::nav_pill(
                                ui,
                                &format!("Plugins & Load Order ({p_on}/{p_total})"),
                                *subtab == ModSubTab::Plugins,
                                None,
                            )
                            .clicked()
                        {
                            *subtab = ModSubTab::Plugins;
                        }
                        if theme::nav_pill(
                            ui,
                            "Collections",
                            *subtab == ModSubTab::Collections,
                            None,
                        )
                        .clicked()
                        {
                            *subtab = ModSubTab::Collections;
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
                                        RichText::new("Drop a mod .zip, .7z or .rar into the box on the left, or browse for files.")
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
                                    .min_scrolled_height(list_max_h)
                                    .max_height(list_max_h)
                                    .scroll_bar_visibility(
                                        egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                    )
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
                                    .min_scrolled_height(list_max_h)
                                    .max_height(list_max_h)
                                    .scroll_bar_visibility(
                                        egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                    )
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
                        ModSubTab::Collections => {
                            egui::Frame::NONE
                                .fill(theme::BG_COMPONENT)
                                .stroke(Stroke::new(
                                    1.0,
                                    if nexus_premium {
                                        OK.gamma_multiply(0.55)
                                    } else {
                                        theme::BORDER_SUBTLE
                                    },
                                ))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(12, 8))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        match &*nexus_user {
                                            Some(Ok(u)) if u.is_premium => {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "⭐ Nexus Premium Active ({}) — full automatic collection downloads enabled",
                                                        u.name
                                                    ))
                                                    .small()
                                                    .strong()
                                                    .color(OK),
                                                );
                                                if ui.button("Clear Key").clicked() {
                                                    *col_action = Some(ColUiAction::ClearNexusKey);
                                                }
                                            }
                                            Some(Ok(u)) => {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "Nexus: {} (Free) — IDM browser queue",
                                                        u.name
                                                    ))
                                                    .small()
                                                    .color(theme::TEXT_MUTED),
                                                );
                                            }
                                            Some(Err(e)) => {
                                                ui.label(
                                                    RichText::new(format!("API key error: {e}"))
                                                        .small()
                                                        .color(ERROR),
                                                );
                                            }
                                            None => {
                                                ui.label(
                                                    RichText::new(
                                                        "Nexus API (Optional — paste Premium key for zero-browser auto downloads):",
                                                    )
                                                    .small()
                                                    .color(theme::TEXT_MUTED),
                                                );
                                            }
                                        }
                                    });
                                    if !nexus_premium {
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            let key_resp = ui.add(
                                                egui::TextEdit::singleline(nexus_api_key)
                                                    .password(!*nexus_key_visible)
                                                    .hint_text("Nexus Premium API key (optional)")
                                                    .desired_width(240.0),
                                            );
                                            if key_resp.changed() {
                                                *nexus_dirty = true;
                                                *nexus_user = None;
                                            }
                                            let enter_key = key_resp.lost_focus()
                                                && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                            if ui
                                                .button(if *nexus_key_visible { "Hide" } else { "Show" })
                                                .clicked()
                                            {
                                                *nexus_key_visible = !*nexus_key_visible;
                                            }
                                            let can_verify =
                                                !nexus_checking && !nexus_api_key.trim().is_empty();
                                            if ui
                                                .add_enabled(
                                                    can_verify,
                                                    theme::primary_button("Verify Key"),
                                                )
                                                .clicked()
                                                || (enter_key && can_verify)
                                            {
                                                *nexus_dirty = true;
                                                *col_action = Some(ColUiAction::VerifyNexusKey);
                                            }
                                            if nexus_checking {
                                                ui.spinner();
                                            }
                                            ui.hyperlink_to(
                                                "Get API key",
                                                "https://next.nexusmods.com/settings/api-keys",
                                            );
                                        });
                                    }
                                });
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                let resp = ui.add(
                                    egui::TextEdit::singleline(collection_input)
                                        .hint_text("Paste Nexus Collection URL, slug, or nxm://…")
                                        .desired_width(300.0),
                                );
                                let enter = resp.lost_focus()
                                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                let can_load = !collection_loading
                                    && !collection_input.trim().is_empty();
                                if ui
                                    .add_enabled(
                                        can_load,
                                        theme::primary_button("Load Collection"),
                                    )
                                    .clicked()
                                    || (enter && can_load)
                                {
                                    *col_action = Some(ColUiAction::LoadInput);
                                }
                                if ui
                                    .add_enabled(
                                        !collection_loading,
                                        egui::Button::new("📦 From .7z/.zip…"),
                                    )
                                    .on_hover_text(
                                        "Open a downloaded Nexus Collection bundle (.7z or .zip containing collection.json)",
                                    )
                                    .clicked()
                                {
                                    *col_action = Some(ColUiAction::PickArchive);
                                }
                                if collection_loading {
                                    ui.spinner();
                                    ui.label(RichText::new("Loading collection…").weak());
                                }
                            });
                            ui.add_space(10.0);

                            if let Some(col) = collection.as_mut() {
                                let total = col.spec.mods.len();
                                let mut needed = 0usize;
                                let mut done = 0usize;
                                let mut failed = 0usize;
                                for (idx, entry) in col.spec.mods.iter().enumerate() {
                                    if entry.optional && !col.include_optional {
                                        continue;
                                    }
                                    needed += 1;
                                    match &col.statuses[idx] {
                                        ColModStatus::Installed | ColModStatus::Skipped => {
                                            done += 1;
                                        }
                                        ColModStatus::Failed(_) => failed += 1,
                                        _ => {}
                                    }
                                }
                                let optional_count =
                                    col.spec.mods.iter().filter(|m| m.optional).count();

                                egui::Frame::NONE
                                    .fill(theme::BG_COMPONENT)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(Margin::same(12))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(
                                                RichText::new(&col.spec.name)
                                                    .size(15.0)
                                                    .strong()
                                                    .color(theme::TEXT_PRIMARY),
                                            );
                                            if !col.spec.author.is_empty() {
                                                ui.label(
                                                    RichText::new(format!(
                                                        "by {}",
                                                        col.spec.author
                                                    ))
                                                    .small()
                                                    .color(theme::TEXT_MUTED),
                                                );
                                            }
                                            if let Some(rev) = col.spec.revision {
                                                ui.label(
                                                    RichText::new(format!("rev {rev}"))
                                                        .small()
                                                        .color(theme::TEXT_MUTED),
                                                );
                                            }
                                            ui.label(
                                                RichText::new(format!(
                                                    "• {total} mods ({optional_count} optional)"
                                                ))
                                                .small()
                                                .color(theme::TEXT_MUTED),
                                            );
                                            if failed > 0 {
                                                ui.label(
                                                    RichText::new(format!("• {failed} failed"))
                                                        .small()
                                                        .color(ERROR),
                                                );
                                            }
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if ui
                                                        .button("✖ Close")
                                                        .on_hover_text("Cancel and close this collection")
                                                        .clicked()
                                                    {
                                                        *col_action =
                                                            Some(ColUiAction::CloseCollection);
                                                    }
                                                },
                                            );
                                        });
                                        ui.add_space(6.0);
                                        let frac = if needed > 0 {
                                            done as f32 / needed as f32
                                        } else {
                                            1.0
                                        };
                                        ui.add(
                                            egui::ProgressBar::new(frac)
                                                .desired_width(ui.available_width())
                                                .text(format!("{done} / {needed} complete")),
                                        );
                                        let any_active_work = col.queue_running
                                            || col.waiting_idx.is_some()
                                            || col.statuses.iter().any(|s| {
                                                matches!(
                                                    s,
                                                    ColModStatus::WaitingBrowser
                                                        | ColModStatus::Downloading
                                                        | ColModStatus::ReadyToInstall(_)
                                                        | ColModStatus::Installing
                                                        | ColModStatus::Failed(_)
                                                )
                                            });
                                        ui.add_space(8.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if col.queue_running {
                                                if ui.button("⏸ Pause Queue").clicked() {
                                                    *col_action = Some(ColUiAction::PauseQueue);
                                                }
                                            } else {
                                                let start_label = if nexus_premium {
                                                    "⚡ Start Premium Queue"
                                                } else {
                                                    "▶ Start Free Queue"
                                                };
                                                let start_tip = if nexus_premium {
                                                    "Uses your Nexus Premium API key to automatically download and install all missing mods"
                                                } else {
                                                    "Opens missing mods in your browser; hands off downloads cleanly and installs automatically"
                                                };
                                                if ui
                                                    .add_enabled(
                                                        !running && done < needed,
                                                        theme::primary_button(start_label),
                                                    )
                                                    .on_hover_text(start_tip)
                                                    .clicked()
                                                {
                                                    *col_action = Some(ColUiAction::StartQueue);
                                                }
                                            }
                                            if ui
                                                .add_enabled(
                                                    any_active_work,
                                                    egui::Button::new(
                                                        RichText::new("✖ Cancel All").color(ERROR),
                                                    ),
                                                )
                                                .on_hover_text(
                                                    "Stop the queue, abort active API downloads, and reset pending/downloading entries",
                                                )
                                                .clicked()
                                            {
                                                *col_action = Some(ColUiAction::CancelAll);
                                            }
                                            if !nexus_premium
                                                && ui
                                                    .add_enabled(
                                                        !running && done < needed,
                                                        egui::Button::new("🌐 Open Next"),
                                                    )
                                                    .clicked()
                                            {
                                                *col_action = Some(ColUiAction::NextInBrowser);
                                            }
                                            if ui
                                                .add_enabled(
                                                    !running,
                                                    egui::Button::new("🔍 Scan Downloads"),
                                                )
                                                .clicked()
                                            {
                                                *col_action = Some(ColUiAction::ScanDownloads);
                                            }
                                            if optional_count > 0 {
                                                ui.checkbox(
                                                    &mut col.include_optional,
                                                    "Include optional",
                                                );
                                            }
                                            ui.checkbox(
                                                &mut col.auto_open_next,
                                                "Auto-continue",
                                            );
                                        });
                                        if let Some(wi) = col.waiting_idx
                                            && let Some(entry) = col.spec.mods.get(wi)
                                        {
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "⏳ Waiting for Slow Download to start for: {} — once the browser download begins in ~/Downloads, SimpleGamesLinux hands it off and opens the next mod.",
                                                    entry.name
                                                ))
                                                .small()
                                                .color(ACCENT),
                                            );
                                        }
                                    });
                                ui.add_space(10.0);

                                let avail_h = (list_max_h - 140.0).max(260.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("collection_mods_scroll")
                                    .min_scrolled_height(avail_h)
                                    .max_height(avail_h)
                                    .scroll_bar_visibility(
                                        egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                    )
                                    .auto_shrink(false)
                                    .show(ui, |ui| {
                                        for (idx, entry) in col.spec.mods.iter().enumerate() {
                                            if !q.is_empty() && !normalize(&entry.name).contains(&q)
                                            {
                                                continue;
                                            }
                                            if entry.optional && !col.include_optional {
                                                continue;
                                            }
                                            let st = &col.statuses[idx];
                                            let row_fill = if matches!(
                                                st,
                                                ColModStatus::WaitingBrowser
                                                    | ColModStatus::Downloading
                                                    | ColModStatus::ReadyToInstall(_)
                                                    | ColModStatus::Installing
                                            ) {
                                                theme::BG_CONTROL
                                            } else {
                                                theme::BG_COMPONENT
                                            };
                                            egui::Frame::NONE
                                                .fill(row_fill)
                                                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                                .corner_radius(CornerRadius::same(8))
                                                .inner_margin(Margin::symmetric(12, 8))
                                                .show(ui, |ui| {
                                                    ui.set_width(ui.available_width());
                                                    ui.horizontal(|ui| {
                                                        ui.vertical(|ui| {
                                                            ui.horizontal_wrapped(|ui| {
                                                                ui.label(
                                                                    RichText::new(&entry.name)
                                                                        .strong()
                                                                        .color(theme::TEXT_PRIMARY),
                                                                );
                                                                if !entry.version.is_empty() {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "v{}",
                                                                            entry.version
                                                                        ))
                                                                        .small()
                                                                        .color(theme::TEXT_MUTED),
                                                                    );
                                                                }
                                                                if !entry.author.is_empty() {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "by {}",
                                                                            entry.author
                                                                        ))
                                                                        .small()
                                                                        .color(theme::TEXT_MUTED),
                                                                    );
                                                                }
                                                                if entry.optional {
                                                                    ui.label(
                                                                        RichText::new("Optional")
                                                                            .small()
                                                                            .color(theme::TEXT_MUTED),
                                                                    );
                                                                }
                                                                if !entry.fomod_choices.is_empty() {
                                                                    ui.label(
                                                                        RichText::new("FOMOD preset")
                                                                            .small()
                                                                            .color(ACCENT),
                                                                    );
                                                                }
                                                            });
                                                            match st {
                                                                ColModStatus::Installed => {
                                                                    ui.label(
                                                                        RichText::new("✔ Installed")
                                                                            .small()
                                                                            .color(OK),
                                                                    );
                                                                }
                                                                ColModStatus::WaitingBrowser => {
                                                                    ui.label(
                                                                        RichText::new(
                                                                            "⏳ Waiting in browser for download start…",
                                                                        )
                                                                        .small()
                                                                        .color(ACCENT),
                                                                    );
                                                                }
                                                                ColModStatus::Downloading => {
                                                                    ui.label(
                                                                        RichText::new(
                                                                            "⬇ Downloading in browser (handed off — installing when complete)",
                                                                        )
                                                                        .small()
                                                                        .color(ACCENT),
                                                                    );
                                                                }
                                                                ColModStatus::ReadyToInstall(_) => {
                                                                    ui.label(
                                                                        RichText::new(
                                                                            "📦 Downloaded — queued to install",
                                                                        )
                                                                        .small()
                                                                        .color(OK),
                                                                    );
                                                                }
                                                                ColModStatus::Installing => {
                                                                    let dl_done = col.dl_progress.0.load(Ordering::Relaxed);
                                                                    let dl_total = col.dl_progress.1.load(Ordering::Relaxed);
                                                                    ui.horizontal(|ui| {
                                                                        ui.spinner();
                                                                        let msg = if dl_total > 0 {
                                                                            format!(
                                                                                "Downloading {} / {}…",
                                                                                fmt_size(dl_done),
                                                                                fmt_size(dl_total)
                                                                            )
                                                                        } else if dl_done > 0 {
                                                                            format!("Downloading {}…", fmt_size(dl_done))
                                                                        } else {
                                                                            "Installing…".to_string()
                                                                        };
                                                                        ui.label(
                                                                            RichText::new(msg)
                                                                                .small()
                                                                                .color(ACCENT),
                                                                        );
                                                                    });
                                                                }
                                                                ColModStatus::Skipped => {
                                                                    ui.label(
                                                                        RichText::new("Skipped")
                                                                            .small()
                                                                            .color(theme::TEXT_MUTED),
                                                                    );
                                                                }
                                                                ColModStatus::Failed(err) => {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "✘ {err}"
                                                                        ))
                                                                        .small()
                                                                        .color(ERROR),
                                                                    );
                                                                }
                                                                ColModStatus::Pending => {
                                                                    let label = if entry.local_bundle_path.is_some() {
                                                                        "Bundled in archive"
                                                                    } else {
                                                                        "Pending"
                                                                    };
                                                                    ui.label(
                                                                        RichText::new(label)
                                                                            .small()
                                                                            .color(theme::TEXT_MUTED),
                                                                    );
                                                                }
                                                            }
                                                        });
                                                        ui.with_layout(
                                                            Layout::right_to_left(Align::Center),
                                                            |ui| {
                                                                match st {
                                                                    ColModStatus::Pending
                                                                    | ColModStatus::WaitingBrowser
                                                                    | ColModStatus::Downloading
                                                                    | ColModStatus::Failed(_) => {
                                                                        if ui.button("Skip").clicked() {
                                                                            *col_action = Some(
                                                                                ColUiAction::SkipRow(idx),
                                                                            );
                                                                        }
                                                                        if ui
                                                                            .add_enabled(
                                                                                !running,
                                                                                egui::Button::new("📁 File…"),
                                                                            )
                                                                            .on_hover_text(
                                                                                "Pick an already-downloaded archive for this mod",
                                                                            )
                                                                            .clicked()
                                                                        {
                                                                            *col_action = Some(
                                                                                ColUiAction::PickRowFile(idx),
                                                                            );
                                                                        }
                                                                        if matches!(
                                                                            entry.source,
                                                                            CollectionSource::Nexus { .. }
                                                                        ) {
                                                                            if nexus_premium
                                                                                && ui
                                                                                    .add_enabled(
                                                                                        !running,
                                                                                        egui::Button::new("⚡ Auto"),
                                                                                    )
                                                                                    .clicked()
                                                                            {
                                                                                *col_action = Some(
                                                                                    ColUiAction::InstallRow(idx),
                                                                                );
                                                                            }
                                                                            if ui
                                                                                .add_enabled(
                                                                                    !running,
                                                                                    egui::Button::new("🌐 Open"),
                                                                                )
                                                                                .clicked()
                                                                            {
                                                                                *col_action = Some(
                                                                                    ColUiAction::OpenRow(idx),
                                                                                );
                                                                            }
                                                                        } else if matches!(
                                                                            entry.source,
                                                                            CollectionSource::Direct { .. }
                                                                        ) && ui
                                                                            .add_enabled(
                                                                                !running,
                                                                                egui::Button::new("⬇ Install"),
                                                                            )
                                                                            .clicked()
                                                                        {
                                                                            *col_action = Some(
                                                                                ColUiAction::InstallRow(idx),
                                                                            );
                                                                        } else if matches!(
                                                                            st,
                                                                            ColModStatus::Failed(_)
                                                                        ) && ui
                                                                            .button("Retry")
                                                                            .clicked()
                                                                        {
                                                                            *col_action = Some(
                                                                                ColUiAction::UnskipOrRetryRow(idx),
                                                                            );
                                                                        }
                                                                    }
                                                                    ColModStatus::Skipped => {
                                                                        if ui.button("Unskip").clicked() {
                                                                            *col_action = Some(
                                                                                ColUiAction::UnskipOrRetryRow(idx),
                                                                            );
                                                                        }
                                                                    }
                                                                    _ => {}
                                                                }
                                                            },
                                                        );
                                                    });
                                                });
                                            ui.add_space(5.0);
                                        }
                                    });
                            } else if !collection_loading {
                                ui.add_space(20.0);
                                egui::Frame::NONE
                                    .fill(theme::BG_COMPONENT)
                                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(Margin::same(16))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.label(
                                            RichText::new("Install Nexus Collections without Vortex")
                                                .size(15.0)
                                                .strong()
                                                .color(theme::TEXT_PRIMARY),
                                        );
                                        ui.add_space(6.0);
                                        for step in [
                                            "1. Paste any Nexus Collection URL or slug above (or open a .7z/.zip collection bundle).",
                                            "2. Click ▶ Start Free Queue — SimpleGamesLinux opens each missing mod in your browser.",
                                            "3. Click Slow Download on Nexus Mods — finished downloads in ~/Downloads install automatically with the collection's FOMOD choices, then open the next mod.",
                                        ] {
                                            ui.label(
                                                RichText::new(step).color(theme::TEXT_MUTED),
                                            );
                                        }
                                    });
                            }
                        }
                    }
                });
        };

        let page_avail_h = ui.available_height();
        let wide = ui.available_width() >= 900.0;
        egui::ScrollArea::vertical()
            .id_salt("mods_page_scroll")
            .auto_shrink(false)
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .show(ui, |ui| {
                if wide {
                    let col_h = page_avail_h.clamp(500.0, 640.0);
                    let list_max_h = (col_h - 104.0).max(360.0);
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(380.0, col_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                render_left_controls(ui, &mut action, &mut mods_off);
                            },
                        );
                        ui.add_space(12.0);
                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), col_h),
                            Layout::top_down(Align::Min),
                            |ui| {
                                render_right_list(
                                    ui,
                                    list_max_h,
                                    &mut mod_search,
                                    &mut subtab,
                                    &mut toggle,
                                    &mut remove_mod,
                                    &mut confirm_remove,
                                    &mut plugin_toggle,
                                    &mut plugin_move,
                                    &mut self.collection_input,
                                    &mut self.collection,
                                    &mut self.lib.settings.nexus_api_key,
                                    &mut self.nexus_key_visible,
                                    &mut self.nexus_user,
                                    &mut nexus_dirty,
                                    &mut col_action,
                                );
                            },
                        );
                    });
                } else {
                    render_left_controls(ui, &mut action, &mut mods_off);
                    render_right_list(
                        ui,
                        420.0,
                        &mut mod_search,
                        &mut subtab,
                        &mut toggle,
                        &mut remove_mod,
                        &mut confirm_remove,
                        &mut plugin_toggle,
                        &mut plugin_move,
                        &mut self.collection_input,
                        &mut self.collection,
                        &mut self.lib.settings.nexus_api_key,
                        &mut self.nexus_key_visible,
                        &mut self.nexus_user,
                        &mut nexus_dirty,
                        &mut col_action,
                    );
                }

                ui.add_space(12.0);
                render_game_health(
                    ui,
                    &mut action,
                    &mut disable_le_mod,
                    &mut disable_skse_dll,
                    &mut turn_off_skse_mods,
                );
            });

        if nexus_dirty {
            self.dirty = true;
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
            let mut removed_ok = false;
            let mut removed_target = None;
            if let Some(d) = &self.mods {
                match mods::remove_for_target(&d.target, &m) {
                    Ok(()) => {
                        removed_ok = true;
                        removed_target = Some(d.target.clone());
                        self.set_status(format!("Removed mod {}.", m.name), false);
                    }
                    Err(e) => self.set_status(e, true),
                }
            }
            if removed_ok
                && let Some(target) = removed_target
                && let Some(col) = &mut self.collection
            {
                let installed_ids = mods::installed_nexus_ids(&target);
                let del_norm = normalize(&m.name);
                for (idx, entry) in col.spec.mods.iter().enumerate() {
                    if col.statuses.get(idx) == Some(&ColModStatus::Installed) {
                        let name_match = !del_norm.is_empty() && normalize(&entry.name) == del_norm;
                        let id_missing = match entry.source {
                            CollectionSource::Nexus { mod_id, .. } => {
                                if name_match {
                                    mods::remove_nexus_id(&target, mod_id);
                                    true
                                } else {
                                    !installed_ids.contains(&mod_id)
                                }
                            }
                            _ => name_match,
                        };
                        if name_match || id_missing {
                            col.statuses[idx] = ColModStatus::Pending;
                            col.opened_in_browser.remove(&idx);
                        }
                    }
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
        if let Some(ca) = col_action {
            match ca {
                ColUiAction::LoadInput => {
                    if let Some(d) = &self.mods {
                        let gid = d.id.clone();
                        let target = d.target.clone();
                        self.load_collection_from_input(&gid, &target);
                    }
                }
                ColUiAction::PickArchive => self.pick_collection_archive(),
                ColUiAction::ScanDownloads => self.scan_downloads_for_collection(false),
                ColUiAction::StartQueue => {
                    if let Some(c) = &mut self.collection {
                        if c.cancel_flag.load(Ordering::Relaxed) {
                            c.cancel_flag = Arc::new(AtomicBool::new(false));
                        }
                        c.queue_running = true;
                        c.auto_open_next = true;
                    }
                    self.scan_downloads_for_collection(true);
                }
                ColUiAction::PauseQueue => {
                    if let Some(c) = &mut self.collection {
                        c.queue_running = false;
                    }
                    self.set_status("Collection queue paused.", false);
                }
                ColUiAction::CancelAll => self.cancel_all_collection_downloads(false),
                ColUiAction::CloseCollection => self.cancel_all_collection_downloads(true),
                ColUiAction::VerifyNexusKey => self.check_nexus_key(),
                ColUiAction::ClearNexusKey => {
                    self.lib.settings.nexus_api_key.clear();
                    self.nexus_user = None;
                    self.dirty = true;
                    self.set_status("Cleared Nexus Mods API key (switched to Free mode).", false);
                }
                ColUiAction::NextInBrowser => {
                    self.open_next_collection_mod_in_browser();
                }
                ColUiAction::OpenRow(idx) => {
                    self.open_collection_mod_in_browser(idx);
                }
                ColUiAction::InstallRow(idx) => {
                    self.install_collection_entry_direct_or_premium(idx);
                }
                ColUiAction::PickRowFile(idx) => {
                    if let Some(name) = self
                        .collection
                        .as_ref()
                        .and_then(|c| c.spec.mods.get(idx))
                        .map(|e| e.name.clone())
                    {
                        self.pick_collection_mod_archive(idx, &name);
                    }
                }
                ColUiAction::SkipRow(idx) => {
                    if let Some(c) = &mut self.collection
                        && idx < c.statuses.len()
                    {
                        c.statuses[idx] = ColModStatus::Skipped;
                        if c.waiting_idx == Some(idx) {
                            c.waiting_idx = None;
                        }
                    }
                    self.scan_downloads_for_collection(true);
                }
                ColUiAction::UnskipOrRetryRow(idx) => {
                    if let Some(c) = &mut self.collection
                        && idx < c.statuses.len()
                    {
                        c.statuses[idx] = ColModStatus::Pending;
                        c.opened_in_browser.remove(&idx);
                    }
                    self.scan_downloads_for_collection(false);
                }
            }
        }
        if let Some(dll) = disable_skse_dll {
            if let Some(d) = &self.mods {
                match mods::disable_skse_plugin_dll(&d.target, &dll) {
                    Ok(()) => self.set_status(format!("Disabled {dll} ({dll}.disabled)."), false),
                    Err(e) => self.set_status(e, true),
                }
            }
            self.refresh_mods();
        }
        if let Some(owners) = turn_off_skse_mods {
            if let Some(d) = &self.mods {
                let target = d.target.clone();
                let mut count = 0usize;
                for m in owners {
                    if let Err(e) = mods::set_enabled_for_target(&target, &m, false) {
                        self.set_status(format!("Couldn't turn off {}: {e}", m.name), true);
                        break;
                    }
                    count += 1;
                }
                if count > 0 {
                    self.set_status(format!("Turned off {count} incompatible mod(s)."), false);
                }
            }
            self.refresh_mods();
        }
        if let Some(folder) = disable_le_mod
            && let Some(d) = &self.mods
            && let Some(m) = d.mods.iter().find(|m| m.folder == folder).cloned()
        {
            let target = d.target.clone();
            match mods::set_enabled_for_target(&target, &m, false) {
                Ok(()) => self.set_status(
                    format!("Turned off {}. Now run the animation generator again (untick it there too).", m.name),
                    false,
                ),
                Err(e) => self.set_status(format!("Couldn't turn off {}: {e}", m.name), true),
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
            Some("wipe-all") => {
                if let Some(d) = &self.mods {
                    self.wipe_mods_prompt = Some(WipeModsPrompt {
                        game_id: d.id.clone(),
                        game_name: game.name.clone(),
                        target: d.target.clone(),
                        count: d.mods.len(),
                    });
                }
            }
            Some("run-behaviors") => self.run_behavior_generator(),
            Some("fix-addrlib") => self.fix_address_library(),
            Some("disable-all-skse-dlls") => {
                if let Some(d) = &self.mods
                    && let Some(report) = &d.skse_report
                {
                    let target = d.target.clone();
                    let files: Vec<String> = report.issues.iter().map(|i| i.file.clone()).collect();
                    let mut n = 0usize;
                    for f in files {
                        if let Err(e) = mods::disable_skse_plugin_dll(&target, &f) {
                            self.set_status(e, true);
                            break;
                        }
                        n += 1;
                    }
                    if n > 0 {
                        self.set_status(format!("Disabled {n} incompatible SKSE DLL(s)."), false);
                    }
                }
                self.refresh_mods();
            }
            Some("turn-off-all-skse-mods") => {
                if let Some(d) = &self.mods
                    && let Some(report) = &d.skse_report
                {
                    let target = d.target.clone();
                    let issues = report.issues.clone();
                    let owners_map = d.skse_plugin_owners.clone();
                    let mut turned_off: HashSet<PathBuf> = HashSet::new();
                    let mut disabled_dlls = 0usize;
                    for issue in issues {
                        let owners = owners_map
                            .get(&issue.file.to_lowercase())
                            .cloned()
                            .unwrap_or_default();
                        if owners.is_empty() {
                            if let Err(e) = mods::disable_skse_plugin_dll(&target, &issue.file) {
                                self.set_status(e, true);
                                break;
                            }
                            disabled_dlls += 1;
                        } else {
                            for m in owners {
                                if turned_off.insert(m.folder.clone())
                                    && let Err(e) = mods::set_enabled_for_target(&target, &m, false)
                                {
                                    self.set_status(format!("Couldn't turn off {}: {e}", m.name), true);
                                    break;
                                }
                            }
                        }
                    }
                    self.set_status(
                        format!(
                            "Turned off {} incompatible mod(s){}.",
                            turned_off.len(),
                            if disabled_dlls > 0 {
                                format!(" and disabled {disabled_dlls} orphan DLL(s)")
                            } else {
                                String::new()
                            }
                        ),
                        false,
                    );
                }
                self.refresh_mods();
            }
            Some("health-refresh") => {
                self.refresh_skyrim_health();
                self.set_status("Rechecked SKSE plugins, Address Library and animations.", false);
            }
            Some("open-skse-log") => {
                if let Some(p) = self.mods.as_ref().and_then(|d| d.skse_report.as_ref()).map(|r| r.log.clone()) {
                    launch::open_path(&p);
                }
            }
            Some("toggle-plugin-issues") => {
                if let Some(d) = &mut self.mods {
                    d.show_all_plugin_issues = !d.show_all_plugin_issues;
                }
            }
            Some("check-deps") => {
                if let Some(d) = &self.mods {
                    let target = d.target.clone();
                    let mut ids: Vec<u64> = mods::installed_nexus_ids(&target).into_iter().collect();
                    ids.sort_unstable();
                    let label = format!("Your {} mods", target.game.edition_label());
                    self.check_requirements(&id, target, ids, label, false);
                }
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
        self.scan_downloads_for_deps();
        if let Some(c) = &self.collection
            && (c.queue_running
                || c.waiting_idx.is_some()
                || c.statuses.iter().any(|s| {
                    matches!(
                        s,
                        ColModStatus::Downloading | ColModStatus::ReadyToInstall(_)
                    )
                }))
            && c.last_scan.elapsed() > Duration::from_millis(850)
        {
            self.scan_downloads_for_collection(true);
        }
        if self.last_downloads_check.elapsed() > Duration::from_secs(30) {
            self.check_downloads();
        } else if self.last_activity_check.elapsed() > Duration::from_secs(3) {
            self.refresh_activity();
        }
        let col_active = self.collection_loading
            || self.collection.as_ref().is_some_and(|c| {
                c.queue_running
                    || c.waiting_idx.is_some()
                    || c.statuses.iter().any(|s| {
                        matches!(
                            s,
                            ColModStatus::Downloading
                                | ColModStatus::ReadyToInstall(_)
                                | ColModStatus::Installing
                        )
                    })
            });
        // Look more often while something could change soon: a prompt that must hide
        // when an installer starts, a game running (for Stop), or a download in progress.
        let busy = !self.running.is_empty()
            || !self.prompts.is_empty()
            || self.activity.installing()
            || !self.activity.steam_running.is_empty()
            || self.loader.progress.is_some();
        let deps_active = self.deps_prompt.is_some()
            || !self.deps_checking.is_empty()
            || !self.deps_downloading.is_empty();
        let interval = if col_active || deps_active {
            Duration::from_millis(800)
        } else if self.console_open {
            Duration::from_millis(500)
        } else if busy {
            Duration::from_secs(3)
        } else {
            Duration::from_secs(30)
        };
        ctx.request_repaint_after(interval);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.check_mods_tab();
        egui::Panel::top("top")
            .frame(theme::bar_frame(theme::BG_HEADER, true))
            .show(ui, |ui| self.top_bar(ui));
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::F12)) {
            self.toggle_console();
        }
        egui::Panel::bottom("status")
            .frame(theme::bar_frame(theme::BG_HEADER, false))
            .show(ui, |ui| self.status_bar(ui));
        if self.console_open {
            egui::Panel::bottom("console")
                .resizable(true)
                .default_size(240.0)
                .min_size(120.0)
                .frame(
                    egui::Frame::NONE
                        .fill(theme::BG_HEADER)
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .inner_margin(Margin::symmetric(12, 8)),
                )
                .show(ui, |ui| self.console_panel(ui));
        }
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

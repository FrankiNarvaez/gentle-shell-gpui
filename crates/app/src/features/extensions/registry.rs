//! The app's extensions: which packages exist, which the person enabled,
//! the runtimes of those that run, their notices and the overlay that
//! plays. One [`Registry`] per app, shared by every window (ADR 0005,
//! Decision 1).
//!
//! The UI never waits for an extension: one task (the pump) wakes when a
//! runtime has something, takes at most [`OUTPUTS_PER_WAKE`] outputs across
//! all of them, round-robin, and wakes itself again when more are left.
//! Files are read off the UI thread.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_channel::{Receiver, Sender};
use gentle_core::extensions::budget::{DRAW, WINDOW};
use gentle_core::extensions::lifecycle::{STOP_WAIT, has_room, to_start};
use gentle_core::extensions::{
    Budget, Manifest, NoticeKey, NoticeQueue, SettingDecl, Supervisor, is_valid_id, resolve,
    validate_set,
};
use gpui_kit::*;
use serde_json::{Map, Value};

use super::discovery::{self, Found};
use super::overlay::Layer;
use super::runtime::{Extension, Input, Output, Start};
use super::saved::{self, Dev, Disabled, Saved};
use crate::shared::backdrop::Frame;
use crate::shared::{language, themes};

/// The most outputs the pump applies per wake, across every extension.
pub const OUTPUTS_PER_WAKE: usize = 32;

/// What the name of a pending storage deletion ends with, after the
/// extension's id ([`Dirs::pending`]). A folder moved aside ends with a
/// number.
const PENDING: &str = ".pending";

/// How often the development folder is looked at.
const DEV_POLL: Duration = Duration::from_secs(1);

/// What the id of a package of the development folder starts with. No
/// folder's name holds a `/`, so it never is an installed package's: neither
/// its thread, its storage nor what is saved about it can be the other's.
const DEV_PREFIX: &str = "dev/";

fn dev_id(folder: &str) -> String {
    format!("{DEV_PREFIX}{folder}")
}

/// Where the extensions' files live, under the app's data folder.
pub(super) struct Dirs {
    /// `<app data>/user-extensions`: the packages, the person's.
    pub packages: PathBuf,
    /// `<app data>/user-extension-data`: each extension's storage.
    pub data: PathBuf,
    /// `<app data>/user-extensions-dev`: the packages being developed.
    pub dev_packages: PathBuf,
    /// `<app data>/user-extension-dev-data`: their storage. The app never
    /// deletes it.
    pub dev_data: PathBuf,
    /// `<app data>/user-extension-data/.removed`: removed folders, moved
    /// here to be deleted (no extension id starts with `.`), and the
    /// storage deletions still pending ([`Dirs::pending`]). Emptied at
    /// start.
    pub removed: PathBuf,
    /// The app's `settings.json`.
    pub settings: PathBuf,
}

impl Dirs {
    pub fn new(root: &Path) -> Self {
        let data = root.join("user-extension-data");
        Self {
            packages: root.join("user-extensions"),
            dev_packages: root.join("user-extensions-dev"),
            dev_data: root.join("user-extension-dev-data"),
            removed: data.join(".removed"),
            data,
            settings: root.join("settings.json"),
        }
    }

    /// The folder package `id`'s storage lives in.
    fn state(&self, id: &str) -> PathBuf {
        match id.strip_prefix(DEV_PREFIX) {
            Some(folder) => self.dev_data.join(folder),
            None => self.data.join(id),
        }
    }

    /// The empty file that says extension `id`'s storage is still to be
    /// deleted: there from a removal that must wait until the storage is
    /// gone, so the next start finishes what this run didn't.
    fn pending(&self, id: &str) -> PathBuf {
        self.removed.join(format!("{id}{PENDING}"))
    }
}

/// A package as listed: valid, or the problems that keep it from running.
struct Package {
    /// What the registry knows it by: its folder's name, after
    /// [`DEV_PREFIX`] when it is in the development folder.
    id: String,
    folder: String,
    path: PathBuf,
    outcome: Result<Valid, Vec<String>>,
}

impl Package {
    fn dev(&self) -> bool {
        self.id.starts_with(DEV_PREFIX)
    }

    fn seen(&self) -> Seen {
        match &self.outcome {
            Ok(valid) => Ok(valid.digest.clone()),
            Err(problems) => Err(problems.clone()),
        }
    }
}

/// What a look at a package of the development folder found: its digest, or
/// its problems.
type Seen = Result<String, Vec<String>>;

struct Valid {
    manifest: Manifest,
    digest: String,
}

struct Running {
    id: String,
    ext: Extension,
    /// Closes once its thread has ended: every sender is the thread's.
    thread: Receiver<()>,
}

/// A stopped extension whose thread hasn't ended.
struct Stopping {
    ext: Extension,
    thread: Receiver<()>,
    /// Which stop it was, so a later stop's wait isn't cut short.
    serial: u64,
    /// Its thread didn't end within [`STOP_WAIT`].
    overdue: bool,
}

/// What waits for an extension's thread to end.
#[derive(Default)]
struct AfterEnd {
    /// It was removed: its data folder, which the thread saves into as it
    /// ends, is deleted then, before any start.
    data: bool,
    /// Its package folder, when removing couldn't move it out of the
    /// extensions folder: deleted where it is once the thread ends, unless
    /// the person enables that id before.
    package: Option<PathBuf>,
    /// It was enabled again: a fresh runtime.
    start: Option<(Manifest, String)>,
}

/// The overlay on screen.
struct Playing {
    id: String,
    started: Instant,
    ends: Instant,
}

/// What a package is doing, for Configuration.
#[derive(Clone, Debug, PartialEq)]
pub enum PackageState {
    /// Enabled and running (or about to start).
    Running,
    /// Never enabled, or turned off by the person.
    Off,
    /// The app disabled it; it stays off until the person enables it again.
    Disabled(Disabled),
    /// Enabled, but its files changed since: it doesn't run until the
    /// person enables it again.
    Changed,
    /// It can't run: the problems, in English, as the author wrote them.
    Rejected(Vec<String>),
    /// Its thread didn't end within [`STOP_WAIT`] of being asked to stop:
    /// it isn't started again and its storage isn't deleted while it lives.
    NotStopped,
    /// Enabled, but not started: `ACTIVE_MAX` others were already active.
    /// Enabling it again once there is room starts it.
    OverLimit,
}

/// A manifest command, its title in the interface language.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandView {
    pub id: String,
    pub title: String,
}

/// A declared setting and its current value (the stored one when it still
/// fits the declaration, else the default).
#[derive(Clone, Debug, PartialEq)]
pub struct SettingView {
    pub decl: SettingDecl,
    pub value: Value,
}

/// One package as Configuration shows it ([`Registry::list`]).
#[derive(Clone, Debug, PartialEq)]
pub struct PackageView {
    /// The folder's name, which is the extension id when the package is
    /// valid; after `dev/` when it is in the development folder.
    pub id: String,
    /// The package's folder.
    pub folder: PathBuf,
    /// The manifest's name in the interface language; the folder's name
    /// when the manifest was rejected.
    pub name: String,
    pub description: Option<String>,
    pub version: Option<String>,
    pub state: PackageState,
    pub commands: Vec<CommandView>,
    pub settings: Vec<SettingView>,
    /// Its log, oldest line first: the running runtime's, or the last one
    /// it had before it stopped (in memory only).
    pub logs: Vec<String>,
    /// The last try to enable it was refused, nothing changed: `ACTIVE_MAX`
    /// extensions were already active. Until one is turned off or removed,
    /// or an enabling succeeds.
    pub refused: bool,
    /// It is in the development folder: it runs without being enabled,
    /// under that folder's consent ([`Registry::set_dev_enabled`]).
    pub dev: bool,
}

/// An extension command for the palette ([`Registry::palette_commands`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteCommand {
    pub extension: String,
    pub command: String,
    /// "*Extension name*: *command title*", in the interface language.
    pub title: String,
    /// Its extension is in the development folder.
    pub dev: bool,
}

/// The app's extensions. Views observe the entity (`cx.observe`): it
/// notifies whenever [`Registry::list`] may have changed, and
/// [`Registry::version`] counts those changes.
pub struct Registry {
    dirs: Dirs,
    app_start: Instant,
    packages: Vec<Package>,
    /// What is known about each package, by id. A development package is
    /// saved as enabled with each content it runs, in memory only; of it,
    /// the file keeps the setting values ([`Self::persist`]).
    saved: BTreeMap<String, Saved>,
    /// The person's consent to run what the development folder holds.
    dev_enabled: bool,
    /// The same as the settings file has it, which the next start follows.
    dev_saved: bool,
    /// Looks at the development folder while there is consent.
    dev_poll: Option<Task<()>>,
    /// What the last look found, by folder name.
    dev_seen: HashMap<String, Seen>,
    /// Development packages whose next start is a reload.
    reloaded: HashSet<String>,
    running: Vec<Running>,
    /// Extensions whose thread hasn't ended yet (running or stopping), or
    /// whose storage is being deleted in place ([`Self::delete_data`]).
    alive: HashSet<String>,
    /// Stopped extensions whose thread hasn't ended: what they log while
    /// ending (a save that failed) reaches their last log once it has; one
    /// that takes over [`STOP_WAIT`] shows as not stopped.
    stopping: HashMap<String, Stopping>,
    /// Counts the stops.
    stops: u64,
    /// Counts the folders moved aside to be deleted.
    discards: u64,
    /// The extension whose last enabling the limit refused.
    refused: Option<String>,
    after_end: HashMap<String, AfterEnd>,
    /// Removed extensions whose storage had to be deleted in place: if it is
    /// still there when one of that id starts, it couldn't be.
    in_place: HashSet<String>,
    /// The last log of extensions that stopped.
    last_logs: HashMap<String, Vec<String>>,
    pub(super) notices: NoticeQueue,
    /// When each visible notice showed, for its timeout.
    shown: HashMap<NoticeKey, Instant>,
    /// Overlays waiting for the one playing, in order, with their length.
    overlays: VecDeque<(String, Duration)>,
    playing: Option<Playing>,
    /// The canvas each extension was last told: width, height, moving.
    canvases: HashMap<String, (f32, f32, bool)>,
    /// Each extension's paints of a frame that took the UI thread longer
    /// than the draw budget, with the draw budget's strike rule.
    slow_paints: HashMap<String, Supervisor>,
    /// The latest frame the windows were asked to paint.
    painted: Option<Arc<Frame>>,
    /// Each open window's layer ([`super::layer`]), kept here so it keeps
    /// its state from frame to frame.
    pub(super) layers: HashMap<WindowId, Entity<Layer>>,
    /// The window that shows the notices and the overlay.
    host: Option<WindowId>,
    /// Where the next round of taking outputs starts.
    cursor: usize,
    scan: u64,
    version: u64,
    wake: Sender<()>,
    ended_tx: Sender<String>,
    ended: Receiver<String>,
    _pump: Task<()>,
    _language: Subscription,
}

impl Registry {
    pub(super) fn new(dirs: Dirs, app_start: Instant, cx: &mut Context<Self>) -> Self {
        let mut saved = themes::read_key(&dirs.settings, saved::KEY)
            .map(|value| saved::from_json(&value))
            .unwrap_or_default();
        let dev = themes::read_key(&dirs.settings, saved::DEV_KEY)
            .map(|value| saved::dev_from_json(&value))
            .unwrap_or_default();
        saved.extend(dev.settings.into_iter().map(|(folder, settings)| {
            let entry = Saved {
                settings,
                ..Default::default()
            };
            (dev_id(&folder), entry)
        }));
        // What an earlier run didn't finish deleting, listed before this one
        // adds anything: storage deletions still pending (a name that isn't
        // an id's is ignored), and what it had moved aside.
        let (mut pending, mut aside) = (Vec::new(), Vec::new());
        for entry in std::fs::read_dir(&dirs.removed)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            match name.strip_suffix(PENDING) {
                Some(id) if is_valid_id(id) => pending.push(id.to_string()),
                Some(_) => {}
                None => aside.push(entry.path()),
            }
        }
        cx.background_executor()
            .spawn(async move {
                for dir in aside {
                    delete_now(&dir);
                }
            })
            .detach();
        let (wake, woken) = async_channel::bounded(1);
        let (ended_tx, ended) = async_channel::unbounded();
        let pump = cx.spawn({
            let wake = wake.clone();
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                loop {
                    let Ok(due) = this.read_with(cx, |r, _| r.next_due()) else {
                        return;
                    };
                    let woke = match due {
                        Some(at) => {
                            let timer = cx
                                .background_executor()
                                .timer(at.saturating_duration_since(Instant::now()));
                            smol::future::or(async { woken.recv().await.is_ok() }, async {
                                timer.await;
                                true
                            })
                            .await
                        }
                        None => woken.recv().await.is_ok(),
                    };
                    if !woke {
                        return;
                    }
                    let Ok(more) = this.update(cx, |r, cx| r.drain(cx)) else {
                        return;
                    };
                    if more {
                        let _ = wake.try_send(());
                    }
                }
            }
        });
        // The extensions follow the interface language, as the app's text does.
        let language = cx.observe_global::<language::InterfaceLanguage>(|this, cx| {
            let code = language::code(cx);
            for running in &this.running {
                running.ext.send(Input::Language(code.clone()));
            }
            this.changed(cx);
        });
        let mut this = Self {
            dirs,
            app_start,
            packages: Vec::new(),
            saved,
            dev_enabled: dev.enabled,
            dev_saved: dev.enabled,
            dev_poll: None,
            dev_seen: HashMap::new(),
            reloaded: HashSet::new(),
            running: Vec::new(),
            alive: HashSet::new(),
            stopping: HashMap::new(),
            stops: 0,
            discards: 0,
            refused: None,
            after_end: HashMap::new(),
            in_place: HashSet::new(),
            last_logs: HashMap::new(),
            notices: NoticeQueue::default(),
            shown: HashMap::new(),
            overlays: VecDeque::new(),
            playing: None,
            canvases: HashMap::new(),
            slow_paints: HashMap::new(),
            painted: None,
            layers: HashMap::new(),
            host: None,
            cursor: 0,
            scan: 0,
            version: 0,
            wake,
            ended_tx,
            ended,
            _pump: pump,
            _language: language,
        };
        // Before anything can start, so none runs with that storage.
        for id in pending {
            this.delete_data(&id, cx);
        }
        this.reload(cx);
        if this.dev_enabled {
            this.poll_dev(cx);
        }
        this
    }
}

/// The API Configuration's Extensions page uses.
#[allow(
    dead_code,
    reason = "Configuration's Extensions page (T6) is the caller; tests use it meanwhile"
)]
impl Registry {
    /// The folder packages are found in (`<app data>/user-extensions`),
    /// created at the first scan when missing.
    pub fn extensions_dir(&self) -> PathBuf {
        self.dirs.packages.clone()
    }

    /// The development folder (`<app data>/user-extensions-dev`), created
    /// once there is consent to run what it holds.
    pub fn dev_dir(&self) -> PathBuf {
        self.dirs.dev_packages.clone()
    }

    /// Whether the person consented to run what the development folder
    /// holds.
    pub fn dev_enabled(&self) -> bool {
        self.dev_enabled
    }

    /// Whether the person took that consent back and it couldn't be saved:
    /// the next start will have it again.
    pub fn dev_withdrawal_unsaved(&self) -> bool {
        self.dev_saved && !self.dev_enabled
    }

    /// Gives or takes back the consent to run whatever the development
    /// folder holds, now and as it changes; saved. Given, the folder is
    /// looked at every [`DEV_POLL`]. Taken back, that ends and every
    /// development extension stops; their storage and settings stay. It
    /// never applies to installed packages.
    pub fn set_dev_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.dev_enabled {
            return;
        }
        self.dev_enabled = on;
        if on {
            self.poll_dev(cx);
        } else {
            self.dev_poll = None;
            self.dev_seen.clear();
            self.refused = None;
            let ids: Vec<String> = self
                .packages
                .iter()
                .filter(|p| p.dev())
                .map(|p| p.id.clone())
                .collect();
            for id in ids {
                self.drop_dev(&id, cx);
            }
        }
        self.persist(DEV_PREFIX);
        self.changed(cx);
    }

    /// Counts the changes the entity notified: a view can tell whether
    /// [`Self::list`] may differ from what it drew.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Every package found, by folder name, those of the development folder
    /// last, with its state, its texts in
    /// the interface language, its commands and settings, and its log.
    pub fn list(&self, cx: &App) -> Vec<PackageView> {
        let lang = language::code(cx);
        self.packages
            .iter()
            .map(|package| {
                let logs = self
                    .running(&package.id)
                    .map(|r| r.ext.logs())
                    .or_else(|| self.last_logs.get(&package.id).cloned())
                    .unwrap_or_default();
                let mut view = PackageView {
                    id: package.id.clone(),
                    folder: package.path.clone(),
                    name: package.folder.clone(),
                    description: None,
                    version: None,
                    state: self.state(package),
                    commands: Vec::new(),
                    settings: Vec::new(),
                    logs,
                    refused: self.refused.as_deref() == Some(package.id.as_str()),
                    dev: package.dev(),
                };
                if let Ok(valid) = &package.outcome {
                    let m = &valid.manifest;
                    let stored = self.stored_settings(&package.id);
                    let values = resolve(&m.settings, &Value::Object(stored));
                    view.name = m.name.get(&lang).to_string();
                    view.description = m.description.as_ref().map(|d| d.get(&lang).to_string());
                    view.version = Some(m.version.clone());
                    view.commands = m
                        .commands
                        .iter()
                        .map(|c| CommandView {
                            id: c.id.clone(),
                            title: c.title.get(&lang).to_string(),
                        })
                        .collect();
                    view.settings = m
                        .settings
                        .iter()
                        .map(|decl| SettingView {
                            decl: decl.clone(),
                            value: values.get(&decl.id).cloned().unwrap_or(Value::Null),
                        })
                        .collect();
                }
                view
            })
            .collect()
    }

    /// Enables package `id`: reads it again (off the UI thread), and when
    /// it is valid stores its digest as the person's consent and starts a
    /// fresh runtime. A package with problems is listed with them instead.
    /// With `ACTIVE_MAX` others active it is refused and nothing about it
    /// changes: its view says so ([`PackageView::refused`]).
    pub fn enable(&mut self, id: &str, cx: &mut Context<Self>) {
        if !is_valid_id(id) {
            return;
        }
        // What is in its folder now is what the person wants: a removal that
        // couldn't move it aside no longer deletes it.
        if let Some(after) = self.after_end.get_mut(id) {
            after.package = None;
        }
        let (dir, folder) = (self.dirs.packages.clone(), id.to_string());
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { discovery::scan_one(&dir, &folder) })
                .await;
            let _ = this.update(cx, |r, cx| r.enable_found(found, cx));
        })
        .detach();
    }

    /// Turns extension `id` off: its runtime stops, its notices and overlay
    /// go, and it stays off (without a reason) until enabled again. A start
    /// waiting for its previous thread to end is dropped.
    pub fn disable(&mut self, id: &str, cx: &mut Context<Self>) {
        self.refused = None;
        if let Some(entry) = self.saved.get_mut(id) {
            entry.enabled = false;
            entry.disabled = None;
            self.persist(id);
        }
        if let Some(after) = self.after_end.get_mut(id) {
            after.start = None;
        }
        self.stop(id, cx);
        self.changed(cx);
    }

    /// Removes package `folder`: stops it, forgets its saved state and
    /// deletes `<user-extensions>/<folder>` and, for a valid id,
    /// `<user-extension-data>/<folder>` once its thread has ended. The
    /// package leaves the extensions folder at once, so a package added
    /// again under that name is a new one, not deleted for this removal;
    /// enabling it waits for the thread and starts without this storage. One
    /// that couldn't be moved out is deleted in place once the thread ends,
    /// whatever is there then, unless the person enables that id before.
    /// Refuses a name that isn't one plain folder directly inside the
    /// extensions folder. Asks nothing: confirming is the caller's.
    pub fn remove(&mut self, folder: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let mut parts = Path::new(folder).components();
        let plain = matches!(parts.next(), Some(Component::Normal(_)))
            && parts.next().is_none()
            && !folder.starts_with('.')
            && !folder.contains(['/', '\\']);
        if !plain {
            return Err(format!(
                "\"{folder}\" is not a folder inside the extensions folder"
            ));
        }
        let package = self.dirs.packages.join(folder);
        let data = is_valid_id(folder);
        self.refused = None;
        self.stop(folder, cx);
        if self.saved.remove(folder).is_some() {
            self.persist(folder);
        }
        self.packages.retain(|p| p.id != folder);
        self.last_logs.remove(folder);
        let package = self.discard(package, cx).err();
        if self.alive.contains(folder) {
            let after = self.after_end.entry(folder.to_string()).or_default();
            after.start = None;
            after.data = data;
            after.package = after.package.take().or(package);
            if data {
                self.mark_pending(folder);
            }
        } else {
            if data {
                self.delete_data(folder, cx);
            }
            delete(package, cx);
        }
        self.changed(cx);
        Ok(())
    }

    /// Looks at the extensions folder again (off the UI thread): new
    /// packages are listed (off), packages whose files changed since they
    /// were enabled stop, enabled ones that aren't running start, the first
    /// by id while fewer than `ACTIVE_MAX` are active.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.scan += 1;
        let (scan, dir) = (self.scan, self.dirs.packages.clone());
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move { discovery::scan(&dir) })
                .await;
            let _ = this.update(cx, |r, cx| {
                if r.scan == scan {
                    r.apply_scan(found, cx);
                }
            });
        })
        .detach();
    }

    /// Sets extension `id`'s setting `key` when `value` fits its
    /// declaration: stored, saved and sent to the running extension
    /// (`settings` event). The error says why not, in English.
    pub fn set_setting(
        &mut self,
        id: &str,
        key: &str,
        value: Value,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let decls = &self
            .manifest(id)
            .ok_or_else(|| format!("unknown extension \"{id}\""))?
            .settings;
        let stored = validate_set(decls, key, &value)?;
        let entry = self.saved.entry(id.to_string()).or_default();
        entry.settings.insert(key.to_string(), stored);
        let values = entry.settings.clone();
        self.persist(id);
        if let Some(running) = self.running(id) {
            running.ext.send(Input::Settings(values));
        }
        self.changed(cx);
        Ok(())
    }
}

impl Registry {
    /// The commands of every running extension, for the palette.
    pub fn palette_commands(&self, cx: &App) -> Vec<PaletteCommand> {
        let lang = language::code(cx);
        let format = language::text(cx, "extensions.palette.command");
        self.running
            .iter()
            .filter_map(|r| Some((&r.id, self.manifest(&r.id)?)))
            .flat_map(|(id, m)| {
                let name = m.name.get(&lang);
                m.commands.iter().map(|c| PaletteCommand {
                    extension: id.clone(),
                    command: c.id.clone(),
                    title: format
                        .replace("{extension}", name)
                        .replace("{command}", c.title.get(&lang)),
                    dev: id.starts_with(DEV_PREFIX),
                })
            })
            .collect()
    }

    /// Runs `extension`'s manifest command `command` (`command` event),
    /// when it is running and declares it.
    pub fn run_command(&self, extension: &str, command: &str) {
        let declared = self
            .manifest(extension)
            .is_some_and(|m| m.commands.iter().any(|c| c.id == command));
        if let Some(running) = self.running(extension).filter(|_| declared) {
            running.ext.send(Input::Command {
                id: command.to_string(),
            });
        }
    }

    // ── Notices (the layer's cards) ──────────────────────────────────────

    /// The person chose `action` on notice `key`.
    pub(super) fn choose(&mut self, key: &NoticeKey, action: &str, cx: &mut Context<Self>) {
        if let Some(closed) = self.notices.close(&key.extension, &key.id) {
            self.shown.remove(key);
            self.showing(closed.shown);
            if let Some(running) = self.running(&key.extension) {
                running.ext.send(Input::Action {
                    notice: key.id.clone(),
                    action: action.to_string(),
                });
            }
            self.redraw(cx);
        }
    }

    /// Notice `key` closed without an action: by the person or its timeout.
    pub(super) fn dismiss(&mut self, key: &NoticeKey, cx: &mut Context<Self>) {
        if let Some(closed) = self.notices.close(&key.extension, &key.id) {
            self.shown.remove(key);
            self.showing(closed.shown);
            if closed.was_visible
                && let Some(running) = self.running(&key.extension)
            {
                running.ext.send(Input::Dismissed {
                    notice: key.id.clone(),
                });
            }
            self.redraw(cx);
        }
    }

    /// The name notice `key` is attributed to, in the interface language.
    pub(super) fn name(&self, extension: &str, cx: &App) -> String {
        self.manifest(extension).map_or_else(
            || extension.to_string(),
            |m| m.name.get(&language::code(cx)).to_string(),
        )
    }

    // ── The overlay (the layer's canvas) ─────────────────────────────────

    /// The overlay playing: its extension and when it started.
    pub(super) fn playing(&self) -> Option<(&str, Instant)> {
        self.playing.as_ref().map(|p| (p.id.as_str(), p.started))
    }

    /// The layer measured extension `id`'s canvas: the extension is told
    /// when the size or whether it may move changed.
    pub(super) fn size_canvas(&mut self, id: &str, width: f32, height: f32, moving: bool) {
        self.tell_canvas(id, (width, height, moving));
    }

    /// The latest frame of extension `id`.
    pub(super) fn frame(&self, id: &str) -> Option<Arc<Frame>> {
        self.running(id)?.ext.frame()
    }

    /// The layer painted extension `id`'s frame in `took` on the UI thread.
    /// The extension paces its next frames by it; a paint longer than the
    /// draw budget (16 ms) for the third time within 60 s stops its overlay
    /// with a line in its log. The extension keeps running: a slow paint
    /// may be the machine's, not the extension's.
    pub(super) fn painted(&mut self, id: &str, took: Duration, cx: &mut Context<Self>) {
        let Some(running) = self.running(id) else {
            return;
        };
        running.ext.send(Input::Painted(took));
        let at = self.app_start.elapsed();
        let third = self
            .slow_paints
            .entry(id.to_string())
            .or_insert_with(|| Supervisor::new(Duration::ZERO))
            .record(at, Budget::Draw, took)
            .is_some();
        if !third || !self.playing.as_ref().is_some_and(|p| p.id == id) {
            return;
        }
        if let Some(running) = self.running(id) {
            running.ext.log(&format!(
                "the overlay was stopped: painting a frame took over {} ms 3 times within {} s (the last {} ms)",
                DRAW.as_millis(),
                WINDOW.as_secs(),
                took.as_millis()
            ));
        }
        self.end_overlay();
        self.redraw(cx);
        self.changed(cx);
    }

    /// Whether window `window`'s layer draws the notices and the overlay:
    /// the active window does, and one window always does (the last active
    /// one while none is). Another window taking over redraws the rest.
    pub(super) fn claim_host(
        &mut self,
        window: WindowId,
        active: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.forget_closed_windows(cx);
        let host_open = self.host.is_some_and(|h| self.layers.contains_key(&h));
        if (active || !host_open) && self.host != Some(window) {
            self.host = Some(window);
            let others: Vec<Entity<Layer>> = self
                .layers
                .iter()
                .filter(|(w, _)| **w != window)
                .map(|(_, l)| l.clone())
                .collect();
            cx.defer(move |cx| {
                for layer in others {
                    layer.update(cx, |_, cx| cx.notify());
                }
            });
        }
        self.host == Some(window)
    }

    // ── Internals ────────────────────────────────────────────────────────

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.version += 1;
        cx.notify();
    }

    /// Every window's layer draws again (notices or the overlay changed).
    fn redraw(&mut self, cx: &mut Context<Self>) {
        self.forget_closed_windows(cx);
        for layer in self.layers.values() {
            layer.update(cx, |_, cx| cx.notify());
        }
    }

    /// Drops the layers of windows that closed.
    pub(super) fn forget_closed_windows(&mut self, cx: &App) {
        let open: HashSet<WindowId> = cx.windows().iter().map(|w| w.window_id()).collect();
        self.layers.retain(|id, _| open.contains(id));
    }

    fn running(&self, id: &str) -> Option<&Running> {
        self.running.iter().find(|r| r.id == id)
    }

    fn manifest(&self, id: &str) -> Option<&Manifest> {
        self.packages
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.outcome.as_ref().ok())
            .map(|v| &v.manifest)
    }

    fn stored_settings(&self, id: &str) -> Map<String, Value> {
        self.saved
            .get(id)
            .map(|s| s.settings.clone())
            .unwrap_or_default()
    }

    fn state(&self, package: &Package) -> PackageState {
        if self.stopping.get(&package.id).is_some_and(|s| s.overdue) {
            return PackageState::NotStopped;
        }
        let valid = match &package.outcome {
            Err(problems) => return PackageState::Rejected(problems.clone()),
            Ok(valid) => valid,
        };
        if self.running(&package.id).is_some() {
            return PackageState::Running;
        }
        match self.saved.get(&package.id) {
            Some(s) if s.enabled && s.digest != valid.digest => PackageState::Changed,
            Some(s) if s.enabled && self.starting(&package.id) => PackageState::Running,
            // Enabled and unchanged, neither running nor waiting to start:
            // the limit kept it from starting.
            Some(s) if s.enabled => PackageState::OverLimit,
            Some(Saved {
                disabled: Some(d), ..
            }) => PackageState::Disabled(d.clone()),
            _ => PackageState::Off,
        }
    }

    /// Writes what is saved about package `id` to the app's `settings.json`,
    /// with the rest of its folder's, keeping the file's other keys. At once,
    /// as the app's other settings are, so two quick changes can't land
    /// swapped.
    fn persist(&mut self, id: &str) {
        let dev = id.starts_with(DEV_PREFIX);
        let (key, value) = if dev {
            let settings = self.saved.iter().filter_map(|(id, saved)| {
                let folder = id.strip_prefix(DEV_PREFIX)?;
                (!saved.settings.is_empty()).then(|| (folder.to_string(), saved.settings.clone()))
            });
            let dev = Dev {
                enabled: self.dev_enabled,
                settings: settings.collect(),
            };
            (saved::DEV_KEY, saved::dev_to_json(&dev))
        } else {
            let installed = self
                .saved
                .iter()
                .filter(|(id, _)| !id.starts_with(DEV_PREFIX));
            (saved::KEY, saved::to_json(installed))
        };
        match themes::write_key(&self.dirs.settings, key, value) {
            Ok(()) if dev => self.dev_saved = self.dev_enabled,
            Ok(()) => {}
            Err(err) => {
                eprintln!("gentle-shell-gpui: could not save the extensions' state: {err}");
            }
        }
    }

    fn apply_scan(&mut self, found: Vec<Found>, cx: &mut Context<Self>) {
        let mut code = HashMap::new();
        let dev = std::mem::take(&mut self.packages)
            .into_iter()
            .filter(Package::dev);
        self.packages = found
            .into_iter()
            .map(|f| {
                let outcome = f.outcome.map(|loaded| {
                    code.insert(f.folder.clone(), loaded.code);
                    Valid {
                        manifest: loaded.manifest,
                        digest: loaded.digest,
                    }
                });
                Package {
                    id: f.folder.clone(),
                    folder: f.folder,
                    path: f.path,
                    outcome,
                }
            })
            .chain(dev)
            .collect();
        // What runs must still be what the person enabled.
        let stale: Vec<String> = self
            .running
            .iter()
            .map(|r| r.id.clone())
            .filter(|id| self.consented(id).is_none())
            .collect();
        for id in stale {
            self.stop(&id, cx);
        }
        self.start_enabled(code, cx);
        self.changed(cx);
    }

    /// Looks at the development folder now and every [`DEV_POLL`] after each
    /// look ends, off the UI thread, until the task is dropped.
    fn poll_dev(&mut self, cx: &mut Context<Self>) {
        let (dir, installed) = (self.dirs.dev_packages.clone(), self.dirs.packages.clone());
        self.dev_poll = Some(cx.spawn(async move |this, cx| {
            loop {
                let (dir, installed) = (dir.clone(), installed.clone());
                let found = cx
                    .background_executor()
                    .spawn(async move { discovery::scan_dev(&dir, &installed) })
                    .await;
                if this.update(cx, |r, cx| r.apply_dev(found, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(DEV_POLL).await;
            }
        }));
    }

    /// What a look at the development folder found. A package counts once
    /// two looks in a row found the same, so one being saved isn't taken
    /// halfway: a new content runs, in place of the one before; a problem
    /// stops it; a package that went is dropped.
    fn apply_dev(&mut self, found: Vec<Found>, cx: &mut Context<Self>) {
        if !self.dev_enabled {
            return;
        }
        let seen = found
            .iter()
            .map(|f| {
                let seen = match &f.outcome {
                    Ok(loaded) => Ok(loaded.digest.clone()),
                    Err(problems) => Err(problems.clone()),
                };
                (f.folder.clone(), seen)
            })
            .collect();
        let before = std::mem::replace(&mut self.dev_seen, seen);
        let gone: Vec<String> = self
            .packages
            .iter()
            .filter(|p| p.dev())
            .filter(|p| !before.contains_key(&p.folder) && !self.dev_seen.contains_key(&p.folder))
            .map(|p| p.id.clone())
            .collect();
        let mut changed = !gone.is_empty();
        for id in gone {
            self.drop_dev(&id, cx);
        }
        let mut code = HashMap::new();
        for f in found {
            let seen = &self.dev_seen[&f.folder];
            if before.get(&f.folder) != Some(seen) {
                continue;
            }
            let id = dev_id(&f.folder);
            let listed = self.packages.iter().find(|p| p.id == id).map(Package::seen);
            if listed.as_ref() != Some(seen) {
                changed = true;
                self.drop_dev(&id, cx);
                if listed.is_some() {
                    self.reloaded.insert(id.clone());
                }
                if let Ok(loaded) = &f.outcome {
                    let entry = self.saved.entry(id.clone()).or_default();
                    entry.enabled = true;
                    entry.digest = loaded.digest.clone();
                }
                self.packages.push(Package {
                    id: id.clone(),
                    folder: f.folder,
                    path: f.path,
                    outcome: match &f.outcome {
                        Ok(loaded) => Ok(Valid {
                            manifest: loaded.manifest.clone(),
                            digest: loaded.digest.clone(),
                        }),
                        Err(problems) => Err(problems.clone()),
                    },
                });
            }
            if let Ok(loaded) = f.outcome {
                code.insert(id, loaded.code);
            }
        }
        self.sort_packages();
        let running = self.running.len();
        self.start_enabled(code, cx);
        if changed || self.running.len() != running {
            self.changed(cx);
        }
    }

    /// Stops development package `id` and takes it off the list, with a
    /// start of it that waits; its storage and setting values stay.
    fn drop_dev(&mut self, id: &str, cx: &mut Context<Self>) {
        self.packages.retain(|p| p.id != id);
        self.reloaded.remove(id);
        if let Some(entry) = self.saved.get_mut(id) {
            *entry = Saved {
                settings: std::mem::take(&mut entry.settings),
                ..Default::default()
            };
        }
        if let Some(after) = self.after_end.get_mut(id) {
            after.start = None;
        }
        self.stop(id, cx);
    }

    /// By folder name, those of the development folder last.
    fn sort_packages(&mut self) {
        self.packages
            .sort_by(|a, b| (a.dev(), &a.folder).cmp(&(b.dev(), &b.folder)));
    }

    /// Starts the enabled, unchanged packages that aren't running and whose
    /// code is in `code` (by id), while there is room.
    fn start_enabled(&mut self, mut code: HashMap<String, String>, cx: &mut Context<Self>) {
        let active = self.active();
        // Those already active (waiting to start, or with a thread that
        // hasn't ended) keep their place; the rest share what is left.
        let (mut start, waiting): (Vec<String>, Vec<String>) = self
            .packages
            .iter()
            .map(|p| &p.id)
            .filter(|id| self.running(id).is_none() && code.contains_key(*id))
            .filter(|id| self.consented(id).is_some())
            .cloned()
            .partition(|id| active.contains(id.as_str()));
        start.extend(to_start(active.len(), waiting));
        for id in start {
            let manifest = self.consented(&id).cloned();
            if let Some((manifest, code)) = manifest.zip(code.remove(&id)) {
                self.start(&id, manifest, code, cx);
            }
        }
    }

    /// The manifest of package `id` when it is valid, enabled and unchanged
    /// since the person enabled it.
    fn consented(&self, id: &str) -> Option<&Manifest> {
        let valid = self
            .packages
            .iter()
            .find(|p| p.id == id)?
            .outcome
            .as_ref()
            .ok()?;
        self.saved
            .get(id)
            .is_some_and(|s| s.enabled && s.digest == valid.digest)
            .then_some(&valid.manifest)
    }

    /// Whether extension `id` waits for its previous thread to end to start.
    fn starting(&self, id: &str) -> bool {
        self.after_end.get(id).is_some_and(|a| a.start.is_some())
    }

    /// Moves `dir` into the removal area at once and deletes it there, off
    /// the UI thread: a folder made at `dir` afterwards is never the one
    /// deleted. Nothing to do when it doesn't exist; `Err(dir)` when it
    /// couldn't be moved (logged).
    fn discard(&mut self, dir: PathBuf, cx: &mut App) -> Result<(), PathBuf> {
        if std::fs::symlink_metadata(&dir).is_err() {
            return Ok(());
        }
        self.discards += 1;
        // Unique across runs: the start's cleanup of an earlier run's
        // folders may not have finished.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        let aside = self
            .dirs
            .removed
            .join(format!("{name}-{nanos}-{}", self.discards));
        match std::fs::create_dir_all(&self.dirs.removed)
            .and_then(|()| std::fs::rename(&dir, &aside))
        {
            Ok(()) => {
                delete(Some(aside), cx);
                Ok(())
            }
            Err(err) => {
                eprintln!(
                    "gentle-shell-gpui: could not move {} aside to delete it: {err}",
                    dir.display()
                );
                Err(dir)
            }
        }
    }

    /// Deletes removed extension `id`'s data folder: moved aside at once, or,
    /// when it can't be, deleted where it is off the UI thread. Until that
    /// ends the extension counts as alive, as if its thread hadn't ended, so
    /// a start waits for it and never sees the folder. Whether it is gone
    /// already. Once it is, the deletion is no longer pending.
    fn delete_data(&mut self, id: &str, cx: &mut App) -> bool {
        let pending = self.dirs.pending(id);
        let Err(data) = self.discard(self.dirs.data.join(id), cx) else {
            clear_pending(&pending);
            return true;
        };
        self.mark_pending(id);
        self.in_place.insert(id.to_string());
        self.alive.insert(id.to_string());
        let (pump, ended, name) = (self.wake.clone(), self.ended_tx.clone(), id.to_string());
        cx.background_executor()
            .spawn(async move {
                if delete_now(&data) {
                    clear_pending(&pending);
                }
                let _ = ended.try_send(name);
                let _ = pump.try_send(());
            })
            .detach();
        false
    }

    /// Records on disk that `id`'s storage is still to be deleted. When it
    /// can't be (logged), the deletion is lost if the app ends first.
    fn mark_pending(&self, id: &str) {
        if let Err(err) = std::fs::create_dir_all(&self.dirs.removed)
            .and_then(|()| std::fs::write(self.dirs.pending(id), ""))
        {
            eprintln!(
                "gentle-shell-gpui: could not record that {id}'s storage is to be deleted: {err}"
            );
        }
    }

    /// The extensions that count toward `ACTIVE_MAX`, each once: every one
    /// whose thread hasn't ended (running, stopping within [`STOP_WAIT`],
    /// or not stopped) and every one waiting to start.
    fn active(&self) -> HashSet<&str> {
        let starting = self
            .after_end
            .iter()
            .filter(|(_, after)| after.start.is_some())
            .map(|(id, _)| id.as_str());
        self.alive
            .iter()
            .map(String::as_str)
            .chain(starting)
            .collect()
    }

    fn enable_found(&mut self, found: Option<Found>, cx: &mut Context<Self>) {
        let Some(found) = found else {
            return;
        };
        let id = found.folder.clone();
        let active = self.active();
        if !active.contains(id.as_str()) && !has_room(active.len()) {
            self.refused = Some(id);
            self.changed(cx);
            return;
        }
        self.refused = None;
        let (valid, code) = match found.outcome {
            Ok(loaded) => (
                Ok(Valid {
                    manifest: loaded.manifest,
                    digest: loaded.digest,
                }),
                Some(loaded.code),
            ),
            Err(problems) => (Err(problems), None),
        };
        let package = Package {
            id: id.clone(),
            folder: id.clone(),
            path: found.path,
            outcome: valid,
        };
        match self.packages.iter_mut().find(|p| p.id == id) {
            Some(slot) => *slot = package,
            None => {
                self.packages.push(package);
                self.sort_packages();
            }
        }
        let Some(code) = code else {
            self.stop(&id, cx);
            self.changed(cx);
            return;
        };
        let digest = self
            .manifest_digest(&id)
            .expect("the package was just listed as valid");
        let entry = self.saved.entry(id.clone()).or_default();
        let same = entry.enabled && entry.digest == digest;
        entry.enabled = true;
        entry.digest = digest;
        entry.disabled = None;
        self.persist(&id);
        if !(same && self.running(&id).is_some()) {
            self.stop(&id, cx);
            let manifest = self.manifest(&id).cloned().expect("listed as valid");
            self.start(&id, manifest, code, cx);
        }
        self.changed(cx);
    }

    fn manifest_digest(&self, id: &str) -> Option<String> {
        self.packages
            .iter()
            .find(|p| p.id == id)?
            .outcome
            .as_ref()
            .ok()
            .map(|v| v.digest.clone())
    }

    /// Starts a fresh runtime for package `id`, once a previous thread of it
    /// has ended.
    fn start(&mut self, id: &str, manifest: Manifest, code: String, cx: &mut Context<Self>) {
        let id = id.to_string();
        if self.alive.contains(&id) {
            self.after_end.entry(id).or_default().start = Some((manifest, code));
            return;
        }
        // A deletion that failed is given up here: at the next start it would
        // take what this runtime stores.
        if !id.starts_with(DEV_PREFIX) {
            clear_pending(&self.dirs.pending(&id));
        }
        let state_dir = self.dirs.state(&id);
        let kept = self.in_place.remove(&id) && std::fs::symlink_metadata(&state_dir).is_ok();
        let (wake, woken) = async_channel::bounded(1);
        let ext = Extension::start(Start {
            manifest,
            code,
            state_dir,
            settings: self.stored_settings(&id),
            language: language::code(cx),
            app_start: self.app_start,
            wake,
        });
        if kept {
            ext.log("its storage may hold data from the extension with this id that was removed: it could not be deleted");
        }
        if self.reloaded.remove(&id) {
            ext.log("reloaded: its files changed");
        }
        // Its pings reach the pump; its channel closing means its thread
        // ended (storage saved), which a new start or a removal waits for.
        let thread = woken.clone();
        let (pump, ended, name) = (self.wake.clone(), self.ended_tx.clone(), id.clone());
        cx.background_executor()
            .spawn(async move {
                while woken.recv().await.is_ok() {
                    let _ = pump.try_send(());
                }
                let _ = ended.try_send(name);
                let _ = pump.try_send(());
            })
            .detach();
        self.alive.insert(id.clone());
        self.last_logs.remove(&id);
        self.canvases.remove(&id);
        self.slow_paints.remove(&id);
        self.running.push(Running { id, ext, thread });
    }

    /// Stops extension `id`'s runtime (its thread ends by itself) and drops
    /// its notices, its overlay and its place in the overlay line. A thread
    /// still alive [`STOP_WAIT`] later shows as not stopped; the UI thread
    /// never waits for it.
    fn stop(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(at) = self.running.iter().position(|r| r.id == id) else {
            return;
        };
        let running = self.running.remove(at);
        running.ext.stop();
        self.slow_paints.remove(id);
        self.last_logs
            .insert(running.id.clone(), running.ext.logs());
        // A thread that already ended (it disabled itself) has nothing left
        // to wait for.
        if self.alive.contains(id) {
            self.stops += 1;
            let (name, serial) = (running.id.clone(), self.stops);
            self.stopping.insert(
                running.id,
                Stopping {
                    ext: running.ext,
                    thread: running.thread,
                    serial,
                    overdue: false,
                },
            );
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(STOP_WAIT).await;
                let _ = this.update(cx, |r, cx| r.not_stopped(&name, serial, cx));
            })
            .detach();
        }
        let shown = self.notices.remove_extension(id);
        self.shown.retain(|key, _| key.extension != id);
        self.showing(shown);
        self.overlays.retain(|(waiting, _)| waiting != id);
        if self.playing.as_ref().is_some_and(|p| p.id == id) {
            self.end_overlay();
        }
        self.redraw(cx);
    }

    /// [`STOP_WAIT`] passed since stop `serial` of extension `id`: if that
    /// thread is still alive it shows as not stopped, with a line in its log.
    /// What waits for it (a start, deleting its storage) still waits. A thread
    /// that has ended, even if the pump hasn't heard yet, is never marked.
    fn not_stopped(&mut self, id: &str, serial: u64, cx: &mut Context<Self>) {
        let Some(stopping) = self
            .stopping
            .get_mut(id)
            .filter(|s| s.serial == serial && !s.overdue && !s.thread.is_closed())
        else {
            return;
        };
        stopping.overdue = true;
        stopping.ext.log(&format!(
            "its thread did not stop within {} s: it isn't started again and its storage isn't deleted until it ends or the app restarts",
            STOP_WAIT.as_secs()
        ));
        self.last_logs.insert(id.to_string(), stopping.ext.logs());
        self.changed(cx);
    }

    /// Notices that just became visible: their timeouts start now.
    fn showing(&mut self, keys: Vec<NoticeKey>) {
        let now = Instant::now();
        for key in keys {
            self.shown.insert(key, now);
        }
    }

    /// When the pump must wake without a ping: a notice's timeout or the
    /// overlay's end.
    fn next_due(&self) -> Option<Instant> {
        let timeouts = self
            .notices
            .center()
            .into_iter()
            .chain(self.notices.corners())
            .filter_map(|e| Some(*self.shown.get(&e.key)? + e.notice.timeout?));
        timeouts.chain(self.playing.as_ref().map(|p| p.ends)).min()
    }

    /// One wake of the pump: ended threads, then up to
    /// [`OUTPUTS_PER_WAKE`] outputs round-robin, a new frame, timeouts and
    /// the overlay's end. Returns whether outputs were left.
    fn drain(&mut self, cx: &mut Context<Self>) -> bool {
        while let Ok(id) = self.ended.try_recv() {
            if let Some(stopping) = self.stopping.remove(&id) {
                if let Some(logs) = self.last_logs.get_mut(&id) {
                    *logs = stopping.ext.logs();
                }
                self.changed(cx);
            }
            // Its storage goes first; deleted in place, `id` comes back here
            // once it is gone.
            let data = self
                .after_end
                .get_mut(&id)
                .is_some_and(|after| std::mem::take(&mut after.data));
            if data && !self.delete_data(&id, cx) {
                continue;
            }
            self.alive.remove(&id);
            if let Some(after) = self.after_end.remove(&id) {
                delete(after.package, cx);
                if let Some((manifest, code)) = after.start {
                    self.start(&id, manifest, code, cx);
                    self.changed(cx);
                }
            }
        }
        let mut taken = Vec::new();
        let count = self.running.len();
        if count > 0 {
            let (mut at, mut empty) = (self.cursor % count, 0);
            while taken.len() < OUTPUTS_PER_WAKE && empty < count {
                let running = &self.running[at];
                match running.ext.take(1).pop() {
                    Some(output) => {
                        empty = 0;
                        taken.push((running.id.clone(), output));
                    }
                    None => empty += 1,
                }
                at = (at + 1) % count;
            }
            self.cursor = at;
        }
        let more = taken.len() == OUTPUTS_PER_WAKE;
        let (mut redraw, mut changed) = (false, false);
        for (id, output) in taken {
            match output {
                Output::Notice {
                    id: notice,
                    notice: body,
                } => {
                    let shown = self.notices.post(&id, &notice, body);
                    self.showing(shown);
                    redraw = true;
                }
                Output::CloseNotice { id: notice } => {
                    let key = NoticeKey::new(&id, &notice);
                    if let Some(closed) = self.notices.close(&id, &notice) {
                        self.shown.remove(&key);
                        self.showing(closed.shown);
                        redraw = true;
                    }
                }
                Output::Overlay { ms } => {
                    self.play(&id, Duration::from_millis(ms));
                    redraw = true;
                }
                Output::Disabled(reason) => {
                    let entry = self.saved.entry(id.clone()).or_default();
                    entry.enabled = false;
                    entry.disabled = Some(Disabled::new(&reason, saved::now_secs()));
                    self.persist(&id);
                    self.stop(&id, cx);
                    changed = true;
                }
                // Already in the runtime's log.
                Output::Log(_) => changed = true,
            }
        }
        let now = Instant::now();
        let expired: Vec<NoticeKey> = self
            .notices
            .center()
            .into_iter()
            .chain(self.notices.corners())
            .filter(|e| {
                matches!((self.shown.get(&e.key), e.notice.timeout), (Some(at), Some(t)) if now >= *at + t)
            })
            .map(|e| e.key.clone())
            .collect();
        for key in expired {
            self.dismiss(&key, cx);
        }
        if self.playing.as_ref().is_some_and(|p| now >= p.ends) {
            self.end_overlay();
            redraw = true;
        }
        if let Some(frame) = self.playing.as_ref().and_then(|p| self.frame(&p.id))
            && !self
                .painted
                .as_ref()
                .is_some_and(|f| Arc::ptr_eq(f, &frame))
        {
            self.painted = Some(frame);
            redraw = true;
        }
        if redraw {
            self.redraw(cx);
        }
        if changed {
            self.changed(cx);
        }
        more
    }

    /// Extension `id` asked to play its overlay for `length`: now, or after
    /// the overlays before it. Playing again restarts its time.
    fn play(&mut self, id: &str, length: Duration) {
        let now = Instant::now();
        if let Some(playing) = self.playing.as_mut().filter(|p| p.id == id) {
            playing.ends = now + length;
        } else if let Some(waiting) = self.overlays.iter_mut().find(|(w, _)| w == id) {
            waiting.1 = length;
        } else if self.playing.is_some() {
            self.overlays.push_back((id.to_string(), length));
        } else {
            self.playing = Some(Playing {
                id: id.to_string(),
                started: now,
                ends: now + length,
            });
        }
    }

    /// The overlay ended: its canvas goes back to no area, and the next one
    /// waiting plays.
    fn end_overlay(&mut self) {
        if let Some(ended) = self.playing.take() {
            self.tell_canvas(&ended.id, (0., 0., false));
        }
        self.painted = None;
        if let Some((id, length)) = self.overlays.pop_front() {
            let now = Instant::now();
            self.playing = Some(Playing {
                id,
                started: now,
                ends: now + length,
            });
        }
    }

    fn tell_canvas(&mut self, id: &str, canvas: (f32, f32, bool)) {
        let told = self.canvases.get(id).copied().unwrap_or((0., 0., false));
        if told == canvas {
            return;
        }
        if let Some(running) = self.running(id) {
            let (width, height, moving) = canvas;
            running.ext.send(Input::Canvas {
                width,
                height,
                moving,
            });
            self.canvases.insert(id.to_string(), canvas);
        }
    }

    /// How many extensions' threads haven't ended (as far as the pump knows),
    /// with those whose storage is being deleted in place.
    #[cfg(test)]
    pub(crate) fn live_threads(&self) -> usize {
        self.alive.len()
    }

    /// Stops every extension: their threads save storage and end. For quit,
    /// so the development folder is no longer looked at either.
    /// A start waiting for a thread to end is dropped, so none begins that
    /// quit doesn't wait for. A storage deletion that waits runs if its thread
    /// ends before the app does, else at the next start.
    pub(super) fn stop_all(&mut self, cx: &mut Context<Self>) -> (usize, Receiver<String>) {
        self.dev_poll = None;
        for after in self.after_end.values_mut() {
            after.start = None;
        }
        let ids: Vec<String> = self.running.iter().map(|r| r.id.clone()).collect();
        for id in ids {
            self.stop(&id, cx);
        }
        (self.alive.len(), self.ended.clone())
    }
}

/// Deletes folder `dir`, when there is one, off the UI thread.
fn delete(dir: Option<PathBuf>, cx: &mut App) {
    if let Some(dir) = dir {
        cx.background_executor()
            .spawn(async move {
                delete_now(&dir);
            })
            .detach();
    }
}

/// Deletes folder `dir` (a link, not what it points to); one that isn't
/// there is fine. Whether it is gone.
fn delete_now(dir: &Path) -> bool {
    if let Err(err) = std::fs::remove_dir_all(dir)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!(
            "gentle-shell-gpui: could not delete {}: {err}",
            dir.display()
        );
        return false;
    }
    true
}

/// Deletes the pending deletion `file` ([`Dirs::pending`]), when there is
/// one.
fn clear_pending(file: &Path) {
    if std::fs::symlink_metadata(file).is_ok()
        && let Err(err) = std::fs::remove_file(file)
    {
        eprintln!(
            "gentle-shell-gpui: could not delete {}: {err}",
            file.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use gpui_kit::TestAppContext;

    use super::super::testing::{Scratch, enable_in_settings, hold, init, install};
    use super::PackageState;

    /// A thread that ended just before its stop wait ran out, with nothing
    /// in between to take the message that it ended, never shows as not
    /// stopped nor logs that it didn't stop.
    #[gpui::test]
    fn a_thread_that_ended_before_the_wait_ran_out_is_not_shown_as_not_stopped(
        cx: &mut TestAppContext,
    ) {
        let scratch = Scratch::new("registry-ended-undrained");
        let root = scratch.path();
        let manifest = r#"{ "api": 0, "id": "quick", "name": "Quick", "version": "1.0.0" }"#;
        install(root, "quick", manifest, "gentle.log('started');");
        enable_in_settings(root, &["quick"]);
        let registry = init(cx, root);
        let view = |cx: &mut TestAppContext| {
            cx.read(|cx| {
                registry
                    .read(cx)
                    .list(cx)
                    .into_iter()
                    .find(|p| p.id == "quick")
            })
        };
        let started = Instant::now();
        while !view(cx).is_some_and(|p| p.state == PackageState::Running) {
            assert!(started.elapsed() < Duration::from_secs(5), "never ran");
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }

        let held = hold(&root.join("user-extension-data").join("quick"));
        registry.update(cx, |r, cx| r.disable("quick", cx));
        drop(held);
        // Nothing runs the app's tasks here: the thread ends, and the
        // message that says so waits.
        let started = Instant::now();
        while !cx.read(|cx| registry.read(cx).stopping["quick"].thread.is_closed()) {
            assert!(started.elapsed() < Duration::from_secs(5), "never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
        registry.update(cx, |r, cx| {
            let serial = r.stopping["quick"].serial;
            r.not_stopped("quick", serial, cx);
        });
        let quick = view(cx).unwrap();
        assert_eq!(quick.state, PackageState::Off);
        assert!(
            !quick.logs.iter().any(|l| l.contains("did not stop")),
            "{:?}",
            quick.logs
        );

        cx.run_until_parked();
        assert_eq!(cx.read(|cx| registry.read(cx).live_threads()), 0);
        assert_eq!(view(cx).unwrap().state, PackageState::Off);
    }
}

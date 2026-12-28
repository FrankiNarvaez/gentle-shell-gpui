//! User extensions (docs/adr/0005-user-extensions.md): JavaScript packages
//! that each run on their own thread and reach the app only through
//! generic, bounded surfaces.
//!
//! - [`discovery`] finds the packages in `<app data>/user-extensions/` and,
//!   in development mode, `<app data>/user-extensions-dev/`.
//! - [`saved`] is what the app keeps about them in its `settings.json`
//!   (`extensions`): enabled, the digest consent is bound to, why the app
//!   disabled one, the setting values.
//! - [`runtime`] runs one extension.
//! - [`Registry`] owns them all: the API Configuration uses, the pump that
//!   takes what the runtimes send, the notices and the overlay.
//! - [`layer`] draws the notices and the overlay over a window.

mod clock;
mod discovery;
mod notices;
mod overlay;
pub mod registry;
pub mod runtime;
pub mod saved;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::time::Instant;

use gpui_kit::*;

use registry::{PaletteCommand, Registry};

struct RegistryGlobal(Entity<Registry>);

impl Global for RegistryGlobal {}

/// Finds the packages in the app's data folder and starts those the person
/// enabled, unchanged since. `app_start` is when the app started
/// (`gentle.uptime()` counts from it). Without a data folder there are no
/// extensions.
pub fn init(app_start: Instant, cx: &mut App) {
    if let Some(root) = crate::shared::data_dir::app() {
        init_at(&root, app_start, cx);
    }
}

/// [`init`] with the app's data folder `root` (tests use a temporary one).
pub(crate) fn init_at(root: &Path, app_start: Instant, cx: &mut App) {
    cx.bind_keys([KeyBinding::new(
        "escape",
        notices::DismissNotice,
        Some(notices::NOTICE_CONTEXT),
    )]);
    let dirs = registry::Dirs::new(root);
    let registry = cx.new(|cx| Registry::new(dirs, app_start, cx));
    cx.set_global(RegistryGlobal(registry.clone()));
    // Quitting stops every extension; each thread saves its storage and
    // ends, and GPUI waits for that up to its shutdown timeout.
    cx.on_app_quit(move |cx| {
        let (alive, ended) = registry.update(cx, |r, cx| r.stop_all(cx));
        async move {
            for _ in 0..alive {
                if ended.recv().await.is_err() {
                    break;
                }
            }
        }
    })
    .detach();
}

/// The app's extensions, once [`init`] ran with a data folder.
pub fn registry(cx: &App) -> Option<Entity<Registry>> {
    cx.try_global::<RegistryGlobal>().map(|g| g.0.clone())
}

/// `window`'s extensions layer, to draw over everything else in it: the
/// overlay and the notices. Always mounted, so it can show them the moment
/// they come; it is empty and takes no input otherwise.
pub fn layer(window: &mut Window, cx: &mut App) -> Option<AnyView> {
    let registry = registry(cx)?;
    let id = window.window_handle().window_id();
    let existing = registry.read(cx).layers.get(&id).cloned();
    let layer = existing.unwrap_or_else(|| {
        let layer = cx.new(|cx| overlay::Layer::new(registry.downgrade(), cx));
        registry.update(cx, |r, cx| {
            r.forget_closed_windows(cx);
            r.layers.insert(id, layer.clone());
        });
        layer
    });
    Some(layer.into())
}

/// The running extensions' commands, for the palette.
pub fn palette_commands(cx: &App) -> Vec<PaletteCommand> {
    registry(cx).map_or_else(Vec::new, |r| r.read(cx).palette_commands(cx))
}

/// Runs an extension's command chosen in the palette.
pub fn run_command(extension: &str, command: &str, cx: &App) {
    if let Some(registry) = registry(cx) {
        registry.read(cx).run_command(extension, command);
    }
}

/// The host as other features' tests drive it: real runtimes over a
/// temporary data folder.
#[cfg(test)]
pub(crate) mod testing {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use gpui_kit::{Entity, TestAppContext, VisualTestContext};

    use super::registry::{PackageState, Registry};
    pub(crate) use super::runtime::tests::{Scratch, hold};

    /// Writes package `id` (its `extension.json` and `main.js`) into the
    /// extensions folder of data folder `root`.
    pub(crate) fn install(root: &Path, id: &str, manifest: &str, main: &str) -> PathBuf {
        let dir = root.join("user-extensions").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.json"), manifest).unwrap();
        std::fs::write(dir.join("main.js"), main).unwrap();
        dir
    }

    /// [`install`], into the development folder.
    pub(crate) fn develop(root: &Path, id: &str, manifest: &str, main: &str) -> PathBuf {
        let dir = root.join("user-extensions-dev").join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("extension.json"), manifest).unwrap();
        std::fs::write(dir.join("main.js"), main).unwrap();
        dir
    }

    /// Two looks at the development folder: what is in it now counts.
    pub(crate) fn settle(cx: &mut VisualTestContext) {
        for _ in 0..2 {
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
    }

    /// Saves packages `ids` of data folder `root` as enabled, with the
    /// digests of their files now, as enabling them would.
    pub(crate) fn enable_in_settings(root: &Path, ids: &[&str]) {
        let found = super::discovery::scan(&root.join("user-extensions"));
        let saved: std::collections::BTreeMap<String, super::saved::Saved> = found
            .into_iter()
            .filter(|f| ids.contains(&f.folder.as_str()))
            .map(|f| {
                let digest = f.outcome.expect("a valid package").digest;
                let entry = super::saved::Saved {
                    enabled: true,
                    digest,
                    ..Default::default()
                };
                (f.folder, entry)
            })
            .collect();
        assert_eq!(saved.len(), ids.len(), "every package found");
        crate::shared::themes::write_key(
            &root.join("settings.json"),
            super::saved::KEY,
            super::saved::to_json(&saved),
        )
        .unwrap();
    }

    /// Starts the extensions over data folder `root` as the app does, with
    /// the interface in English.
    pub(crate) fn init(cx: &mut TestAppContext, root: &Path) -> Entity<Registry> {
        // The extensions' threads wake the app's tasks from outside the
        // test scheduler.
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::shared::themes::init(cx);
            crate::shared::backdrop::init(cx);
            crate::shared::language::use_for_test("en", cx);
            super::init_at(root, Instant::now(), cx);
            super::registry(cx).expect("initialized")
        })
    }

    /// Draws and lets the threads work until `done`, or fails after 5 s.
    pub(crate) fn wait(
        cx: &mut VisualTestContext,
        what: &str,
        mut done: impl FnMut(&mut VisualTestContext) -> bool,
    ) {
        let started = Instant::now();
        loop {
            cx.run_until_parked();
            cx.update(|window, cx| {
                let _ = window.draw(cx);
            });
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "timed out waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Package `id`'s state, when it is listed.
    pub(crate) fn state(
        registry: &Entity<Registry>,
        id: &str,
        cx: &mut VisualTestContext,
    ) -> Option<PackageState> {
        cx.update(|_, cx| {
            registry
                .read(cx)
                .list(cx)
                .into_iter()
                .find(|p| p.id == id)
                .map(|p| p.state)
        })
    }
}

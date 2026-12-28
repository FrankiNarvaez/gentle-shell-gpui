//! The host driven as the app drives it: a test window with the
//! extensions layer, real runtimes on their threads, real files in a
//! temporary data folder.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gentle_core::extensions::NoticeKey;
use gpui_kit::{
    AppContext as _, Context, Entity, IntoElement, Modifiers, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use gentle_core::extensions::lifecycle::STOP_WAIT;

use super::registry::{PackageState, PackageView, Registry};
use super::runtime::tests::{Scratch, hold};
use super::saved::Reason;
use super::testing::enable_in_settings;
use crate::shared::{language, themes};

const MS: Duration = Duration::from_millis(1);

/// A window that draws only the extensions layer.
struct Root;

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().children(super::layer(window, cx))
    }
}

fn setup<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (Entity<Registry>, &'a mut VisualTestContext) {
    // The extensions' threads wake the app's tasks from outside the test
    // scheduler.
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        themes::init(cx);
        crate::shared::backdrop::init(cx);
        language::use_for_test("en", cx);
        super::init_at(root, Instant::now(), cx);
    });
    let registry = cx.update(|cx| super::registry(cx).expect("initialized"));
    let (_, vcx) = cx.add_window_view(|_, _| Root);
    vcx.update(|window, _| window.activate_window());
    vcx.run_until_parked();
    (registry, vcx)
}

fn install(root: &Path, id: &str, manifest: &str, main: &str) -> PathBuf {
    let dir = root.join("user-extensions").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("extension.json"), manifest).unwrap();
    std::fs::write(dir.join("main.js"), main).unwrap();
    dir
}

fn install_example(root: &Path, name: &str) -> PathBuf {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/extensions/examples")
        .join(name);
    let read = |file: &str| std::fs::read_to_string(example.join(file)).unwrap();
    install(root, name, &read("extension.json"), &read("main.js"))
}

fn manifest(id: &str, extra: &str) -> String {
    format!(r#"{{ "api": 0, "id": "{id}", "name": "{id} name", "version": "1.0.0" {extra} }}"#)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    cx.run_until_parked();
}

/// Draws and lets the threads work until `done`, or fails after 5 s.
fn wait(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let started = Instant::now();
    loop {
        draw(cx);
        if done(cx) {
            return;
        }
        assert!(
            started.elapsed() < 5000 * MS,
            "timed out waiting for {what}"
        );
        std::thread::sleep(5 * MS);
    }
}

fn view(registry: &Entity<Registry>, id: &str, cx: &mut VisualTestContext) -> Option<PackageView> {
    cx.update(|_, cx| registry.read(cx).list(cx).into_iter().find(|p| p.id == id))
}

fn state(
    registry: &Entity<Registry>,
    id: &str,
    cx: &mut VisualTestContext,
) -> Option<PackageState> {
    view(registry, id, cx).map(|p| p.state)
}

fn wait_state(
    registry: &Entity<Registry>,
    id: &str,
    what: &str,
    cx: &mut VisualTestContext,
    mut want: impl FnMut(&PackageState) -> bool,
) {
    wait(cx, what, |cx| {
        state(registry, id, cx).is_some_and(|s| want(&s))
    });
}

fn logged(registry: &Entity<Registry>, id: &str, line: &str, cx: &mut VisualTestContext) {
    wait(cx, line, |cx| {
        view(registry, id, cx).is_some_and(|p| p.logs.iter().any(|l| l.contains(line)))
    });
}

fn saved(root: &Path, id: &str) -> Value {
    themes::read_key(&root.join("settings.json"), "extensions")
        .and_then(|v| v.get(id).cloned())
        .unwrap_or(Value::Null)
}

fn enable(registry: &Entity<Registry>, id: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable(id, cx)));
    wait_state(registry, id, "running", cx, |s| *s == PackageState::Running);
}

fn palette(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        super::palette_commands(cx)
            .into_iter()
            .map(|c| c.title)
            .collect()
    })
}

fn corner_bodies(registry: &Entity<Registry>, cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        registry
            .read(cx)
            .notices
            .corners()
            .iter()
            .map(|e| e.notice.body.clone())
            .collect()
    })
}

/// The hello example end to end: found off, enabled with its digest
/// saved, its command in the palette shows a corner notice naming it, an
/// action reaches it and its stored count goes up; disabled, its command
/// and notice go.
#[gpui::test]
fn hello_runs_end_to_end_from_enabling_to_an_action(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-hello");
    let root = scratch.path();
    install_example(root, "hello");
    let (registry, cx) = setup(cx, root);

    wait_state(&registry, "hello", "found", cx, |s| *s == PackageState::Off);
    assert!(palette(cx).is_empty());
    assert_eq!(saved(root, "hello"), Value::Null);

    enable(&registry, "hello", cx);
    let entry = saved(root, "hello");
    assert_eq!(entry["enabled"], json!(true));
    assert_eq!(entry["digest"].as_str().map(str::len), Some(64));
    assert_eq!(entry["disabled"], Value::Null);
    assert_eq!(palette(cx), ["Hello: Say hello"]);

    cx.update(|_, cx| super::run_command("hello", "say-hello", cx));
    wait(cx, "the corner notice", |cx| {
        cx.debug_bounds("ext-notice-hello-hello").is_some()
    });
    assert_eq!(corner_bodies(&registry, cx), ["You have clicked 0 times."]);
    assert_eq!(
        cx.update(|_, cx| registry.read(cx).name("hello", cx)),
        "Hello"
    );

    let click = cx
        .debug_bounds("ext-notice-hello-hello-action-click")
        .unwrap();
    cx.simulate_click(click.center(), Modifiers::none());
    wait(cx, "the count shown again", |cx| {
        corner_bodies(&registry, cx) == ["You have clicked 1 times."]
    });

    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("hello", cx)));
    draw(cx);
    assert_eq!(state(&registry, "hello", cx), Some(PackageState::Off));
    assert!(palette(cx).is_empty());
    assert!(corner_bodies(&registry, cx).is_empty());
    assert!(cx.debug_bounds("ext-notice-hello-hello").is_none());
    assert_eq!(saved(root, "hello")["enabled"], json!(false));
    // Its thread saved the count as it stopped.
    let storage = root.join("user-extension-data/hello/storage.json");
    wait(cx, "the storage saved", |_| {
        std::fs::read_to_string(&storage)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_some_and(|v| v["clicks"] == json!(1))
    });
}

/// Consent is bound to the content: a package changed after it was
/// enabled stops and doesn't start again, at reload or at the next start,
/// until enabled again.
#[gpui::test]
fn a_package_changed_after_enabling_does_not_run(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-changed");
    let root = scratch.path();
    let dir = install(root, "probe", &manifest("probe", ""), "gentle.log('v1');");
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "probe", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "probe", cx);
    logged(&registry, "probe", "v1", cx);

    std::fs::write(dir.join("main.js"), "gentle.log('v2');").unwrap();
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    // The scan applied, and the stopped thread ended with nothing left to
    // run after it: a start, at the scan or once that thread ended, would
    // leave a live thread (a runtime runs until it is stopped).
    wait(cx, "changed, its thread ended", |cx| {
        state(&registry, "probe", cx) == Some(PackageState::Changed) && live(&registry, cx) == 0
    });
    draw(cx);
    assert_eq!(live(&registry, cx), 0);
    assert_eq!(state(&registry, "probe", cx), Some(PackageState::Changed));
    let logs = view(&registry, "probe", cx).unwrap().logs;
    assert!(!logs.iter().any(|l| l.contains("v2")), "{logs:?}");
    assert_eq!(saved(root, "probe")["enabled"], json!(true));

    enable(&registry, "probe", cx);
    logged(&registry, "probe", "v2", cx);
}

/// The code of an enabled package whose `main.js` is then spelled another
/// way never runs, whether or not the file system tells them apart.
#[gpui::test]
fn main_spelled_differently_does_not_run(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-main-case");
    let root = scratch.path();
    let dir = install(root, "probe", &manifest("probe", ""), "gentle.log('v1');");
    std::fs::rename(dir.join("main.js"), dir.join("main.JS")).unwrap();
    // A consent that covers the manifest alone, as a digest that passed
    // `main.JS` over would be.
    let covered = manifest("probe", "");
    let mut hasher = Sha256::new();
    hasher.update(b"extension.json\0");
    hasher.update((covered.len() as u64).to_le_bytes());
    hasher.update(&covered);
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    themes::write_key(
        &root.join("settings.json"),
        "extensions",
        json!({ "probe": { "enabled": true, "digest": digest } }),
    )
    .unwrap();
    std::fs::write(dir.join("main.JS"), "gentle.log('v2');").unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "probe", "found", cx, |_| true);
    let found = state(&registry, "probe", cx).unwrap();
    assert!(matches!(found, PackageState::Rejected(_)), "{found:?}");
    assert_eq!(live(&registry, cx), 0);
    assert!(view(&registry, "probe", cx).unwrap().logs.is_empty());
}

/// A runaway is disabled: the reason is saved, its notices go, and
/// enabling it again starts a fresh runtime.
#[gpui::test]
fn a_runaway_is_disabled_with_its_reason_saved_and_its_notices_removed(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-runaway");
    let root = scratch.path();
    let code = "
        gentle.log('started');
        gentle.notify({ id: 'n', title: 'Soon gone' });
        gentle.after(300, () => gentle.every(10, () => { for (;;) {} }));";
    install(root, "spin", &manifest("spin", ""), code);
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "spin", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "spin", cx);
    wait(cx, "its notice", |cx| {
        cx.debug_bounds("ext-notice-spin-n").is_some()
    });

    wait_state(
        &registry,
        "spin",
        "disabled",
        cx,
        |s| matches!(s, PackageState::Disabled(d) if d.reason == Reason::Overrun),
    );
    assert!(cx.debug_bounds("ext-notice-spin-n").is_none());
    assert!(corner_bodies(&registry, cx).is_empty());
    let entry = saved(root, "spin");
    assert_eq!(entry["enabled"], json!(false));
    assert_eq!(entry["disabled"]["reason"], json!("overrun"));
    assert!(entry["disabled"]["at"].as_u64().unwrap() > 0);
    let logs = view(&registry, "spin", cx).unwrap().logs;
    assert_eq!(
        logs.iter().filter(|l| *l == "started").count(),
        1,
        "{logs:?}"
    );

    enable(&registry, "spin", cx);
    assert_eq!(saved(root, "spin")["disabled"], Value::Null);
    wait(cx, "a fresh runtime", |cx| {
        view(&registry, "spin", cx).is_some_and(|p| p.logs.first().is_some_and(|l| l == "started"))
            && cx.debug_bounds("ext-notice-spin-n").is_some()
    });
}

/// The runaway example disables itself, about 6 s after it starts.
#[gpui::test]
fn the_runaway_example_disables_itself(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-runaway-example");
    let root = scratch.path();
    install_example(root, "runaway");
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "runaway", "found", cx, |s| {
        *s == PackageState::Off
    });
    enable(&registry, "runaway", cx);
    let started = Instant::now();
    while !matches!(
        state(&registry, "runaway", cx),
        Some(PackageState::Disabled(_))
    ) {
        assert!(started.elapsed() < 12_000 * MS, "still running");
        draw(cx);
        std::thread::sleep(20 * MS);
    }
    assert_eq!(
        saved(root, "runaway")["disabled"]["reason"],
        json!("overrun")
    );
}

/// Removing deletes the package and its data once its thread ended, and
/// refuses anything but one folder directly inside the extensions folder.
#[gpui::test]
fn remove_deletes_both_folders_and_refuses_other_paths(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-remove");
    let root = scratch.path();
    let code = "gentle.storage.set('n', 1);";
    let package = install(root, "keep", &manifest("keep", ""), code);
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "keep", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "keep", cx);
    let data = root.join("user-extension-data/keep");

    for bad in ["", ".", "..", "../outside", "a/b", "a\\b", ".hidden"] {
        let refused = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove(bad, cx)));
        assert!(refused.is_err(), "{bad:?} was accepted");
    }
    assert!(outside.exists() && package.exists());

    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("keep", cx)));
    assert_eq!(removed, Ok(()));
    wait(cx, "both folders deleted", |_| {
        !package.exists() && !data.exists()
    });
    assert!(view(&registry, "keep", cx).is_none());
    assert_eq!(saved(root, "keep"), Value::Null);
    assert!(outside.exists());
}

/// How many extensions' threads haven't ended.
fn live(registry: &Entity<Registry>, cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| registry.read(cx).live_threads())
}

/// Stops every extension and waits for their threads to end, for a test
/// that ends with extensions running: a thread saves its storage as it
/// ends, which would make the scratch folder again once it is deleted.
fn end_all(registry: &Entity<Registry>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        registry.update(cx, |r, cx| {
            r.stop_all(cx);
        })
    });
    wait(cx, "their threads ended", |cx| live(registry, cx) == 0);
}

const NOT_STOPPED_LINE: &str = "its thread did not stop within 5 s";

/// A stopped extension whose thread hasn't ended 5 s later shows as not
/// stopped, with a line in its log; enabling it again waits for its thread
/// to end, then starts a fresh runtime. A thread that ends in time never
/// shows as not stopped.
#[gpui::test]
fn a_thread_that_does_not_stop_in_time_shows_as_not_stopped(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-not-stopped");
    let root = scratch.path();
    install(
        root,
        "stuck",
        &manifest("stuck", ""),
        "gentle.log('started');",
    );
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "stuck", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "stuck", cx);
    logged(&registry, "stuck", "started", cx);

    let held = hold(&root.join("user-extension-data").join("stuck"));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("stuck", cx)));
    draw(cx);
    assert_eq!(state(&registry, "stuck", cx), Some(PackageState::Off));
    cx.executor().advance_clock(STOP_WAIT - MS);
    draw(cx);
    assert_eq!(state(&registry, "stuck", cx), Some(PackageState::Off));
    cx.executor().advance_clock(MS);
    wait_state(&registry, "stuck", "not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    logged(&registry, "stuck", NOT_STOPPED_LINE, cx);

    // Enabling it again keeps waiting for its thread, shown as not stopped.
    // A start would happen as it is saved, or when the held thread ends.
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("stuck", cx)));
    wait(cx, "enabled again", |_| {
        saved(root, "stuck")["enabled"] == json!(true)
    });
    assert_eq!(
        state(&registry, "stuck", cx),
        Some(PackageState::NotStopped)
    );
    assert!(palette(cx).is_empty());
    let logs = view(&registry, "stuck", cx).unwrap().logs;
    assert_eq!(
        logs.iter().filter(|l| *l == "started").count(),
        1,
        "{logs:?}"
    );

    // Once it ends, what waited runs: a fresh runtime.
    drop(held);
    wait(cx, "a fresh runtime", |cx| {
        state(&registry, "stuck", cx) == Some(PackageState::Running)
            && view(&registry, "stuck", cx).is_some_and(|p| p.logs == ["started"])
    });

    // A stop whose thread ends in time.
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("stuck", cx)));
    wait(cx, "its thread ended", |cx| live(&registry, cx) == 0);
    cx.executor().advance_clock(STOP_WAIT);
    draw(cx);
    assert_eq!(state(&registry, "stuck", cx), Some(PackageState::Off));
    let logs = view(&registry, "stuck", cx).unwrap().logs;
    assert!(
        !logs.iter().any(|l| l.contains(NOT_STOPPED_LINE)),
        "{logs:?}"
    );
}

/// Turning an extension off while its start waits for a thread that
/// doesn't end cancels that start: once the thread ends it stays off.
#[gpui::test]
fn disabling_while_a_start_waits_for_a_stuck_thread_cancels_the_start(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-disable-pending-start");
    let root = scratch.path();
    install(
        root,
        "stuck",
        &manifest("stuck", ""),
        "gentle.log('started');",
    );
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "stuck", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "stuck", cx);
    let held = hold(&root.join("user-extension-data").join("stuck"));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("stuck", cx)));
    cx.executor().advance_clock(STOP_WAIT);
    wait_state(&registry, "stuck", "not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("stuck", cx)));
    wait(cx, "enabled again", |_| {
        saved(root, "stuck")["enabled"] == json!(true)
    });
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("stuck", cx)));
    assert_eq!(saved(root, "stuck")["enabled"], json!(false));

    drop(held);
    wait_state(&registry, "stuck", "its thread ended", cx, |s| {
        *s != PackageState::NotStopped
    });
    assert_eq!(state(&registry, "stuck", cx), Some(PackageState::Off));
    assert_eq!(live(&registry, cx), 0);
    assert_eq!(saved(root, "stuck")["enabled"], json!(false));
    let logs = view(&registry, "stuck", cx).unwrap().logs;
    assert!(
        logs.iter().any(|l| l.contains(NOT_STOPPED_LINE)),
        "the first thread's log, not a fresh one: {logs:?}"
    );
}

/// Removing an extension whose thread doesn't end takes its package out of
/// the extensions folder at once (not listed again) and keeps its storage
/// while the thread lives; the storage is deleted once it ends. The pending
/// deletion is on disk meanwhile.
#[gpui::test]
fn removing_a_thread_that_does_not_stop_keeps_its_storage_while_it_lives(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-not-stopped-remove");
    let root = scratch.path();
    let package = install(
        root,
        "gone",
        &manifest("gone", ""),
        "gentle.storage.set('n', 1);",
    );
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":0}"#).unwrap();
    let pending = root.join("user-extension-data/.removed/gone.pending");
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "gone", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "gone", cx);

    let held = hold(&data);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    assert_eq!(saved(root, "gone"), Value::Null);
    assert!(!package.exists());
    // A deletion would run on the app's tasks, which `draw` runs.
    cx.executor().advance_clock(STOP_WAIT);
    draw(cx);
    assert!(data.join("storage.json").exists());
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    draw(cx);
    assert!(view(&registry, "gone", cx).is_none());
    assert_eq!(live(&registry, cx), 1);
    assert!(data.join("storage.json").exists());
    assert!(pending.exists(), "the pending deletion isn't on disk");

    drop(held);
    wait(cx, "both folders deleted", |_| {
        !package.exists() && !data.exists()
    });
    assert!(!pending.exists());
}

/// A package added again under the name of one removed while its thread
/// lives is a new package: listed (as not stopped while that thread
/// lives), and kept when the thread ends; only the removed one's storage is
/// deleted.
#[gpui::test]
fn a_package_added_again_after_removing_is_not_deleted_when_the_old_thread_ends(
    cx: &mut TestAppContext,
) {
    let scratch = Scratch::new("host-remove-readd");
    let root = scratch.path();
    let package = install(root, "gone", &manifest("gone", ""), "gentle.log('old');");
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "gone", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "gone", cx);

    let held = hold(&data);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    install(root, "gone", &manifest("gone", ""), "gentle.log('new');");
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    cx.executor().advance_clock(STOP_WAIT);
    wait_state(&registry, "gone", "listed as not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    assert!(data.join("storage.json").exists());

    drop(held);
    wait(cx, "the old thread ended and its storage deleted", |cx| {
        live(&registry, cx) == 0 && !data.exists()
    });
    assert_eq!(
        std::fs::read_to_string(package.join("main.js")).unwrap(),
        "gentle.log('new');"
    );
    assert_eq!(state(&registry, "gone", cx), Some(PackageState::Off));
}

/// Enabling a package added again while the removed one's thread lives
/// waits for that thread, then starts with empty storage: the removed
/// one's is deleted first, never inherited.
#[gpui::test]
fn a_package_added_again_and_enabled_starts_without_the_removed_storage(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-remove-readd-enable");
    let root = scratch.path();
    let package = install(root, "gone", &manifest("gone", ""), "gentle.log('old');");
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "gone", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "gone", cx);

    let held = hold(&data);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    let code = "gentle.log('n ' + JSON.stringify(gentle.storage.get('n') ?? null));";
    install(root, "gone", &manifest("gone", ""), code);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    wait_state(&registry, "gone", "listed", cx, |_| true);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("gone", cx)));
    wait(cx, "enabled", |_| {
        saved(root, "gone")["enabled"] == json!(true)
    });
    // It waits for the old thread, which still holds the old storage.
    assert_eq!(live(&registry, cx), 1);
    assert!(data.join("storage.json").exists());

    drop(held);
    logged(&registry, "gone", "n null", cx);
    assert_eq!(state(&registry, "gone", cx), Some(PackageState::Running));
    assert!(package.join("main.js").exists());
}

/// When a removed package can't be moved aside, removing works as it did
/// before: the package stays in its folder while its thread lives, and both
/// folders are deleted where they are once it ends.
#[gpui::test]
fn a_package_that_cannot_be_moved_aside_is_deleted_in_place_once_its_thread_ends(
    cx: &mut TestAppContext,
) {
    let scratch = Scratch::new("host-remove-in-place");
    let root = scratch.path();
    let package = install(root, "gone", &manifest("gone", ""), "gentle.log('old');");
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    // A file where the removal area goes: nothing can be moved into it.
    std::fs::write(root.join("user-extension-data").join(".removed"), "").unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "gone", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "gone", cx);

    let held = hold(&data);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    draw(cx);
    assert!(package.join("main.js").exists() && data.join("storage.json").exists());

    drop(held);
    wait(cx, "both folders deleted", |_| {
        !package.exists() && !data.exists()
    });
}

/// When a removed package couldn't be moved aside, one put in its place and
/// enabled before the old thread ends is the person's: it isn't deleted for
/// that removal, and starts without the removed one's storage.
#[gpui::test]
fn a_package_enabled_again_after_it_could_not_be_moved_aside_is_kept(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-remove-in-place-readd");
    let root = scratch.path();
    let package = install(root, "gone", &manifest("gone", ""), "gentle.log('old');");
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    // A file where the removal area goes: nothing can be moved into it.
    std::fs::write(root.join("user-extension-data").join(".removed"), "").unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "gone", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "gone", cx);

    let held = hold(&data);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    let code = "gentle.log('n ' + JSON.stringify(gentle.storage.get('n') ?? null));";
    install(root, "gone", &manifest("gone", ""), code);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("gone", cx)));
    wait(cx, "enabled", |_| {
        saved(root, "gone")["enabled"] == json!(true)
    });

    drop(held);
    logged(&registry, "gone", "n null", cx);
    // A deletion would run on the app's tasks, which `draw` runs.
    draw(cx);
    assert_eq!(
        std::fs::read_to_string(package.join("main.js")).unwrap(),
        code
    );
    end_all(&registry, cx);
}

/// Storage that can't be moved aside is deleted where it is, off the UI
/// thread: nothing is deleted while `remove` runs, and an extension of that
/// id enabled meanwhile waits for it, then starts with empty storage.
#[gpui::test]
fn storage_deleted_in_place_is_off_the_ui_thread_and_a_start_waits_for_it(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-storage-in-place");
    let root = scratch.path();
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    // A file where the removal area goes: nothing can be moved into it.
    std::fs::write(root.join("user-extension-data").join(".removed"), "").unwrap();
    let (registry, cx) = setup(cx, root);

    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    assert!(
        data.join("storage.json").exists(),
        "deleted on the UI thread"
    );
    // What a start waits for.
    assert_eq!(live(&registry, cx), 1);
    let code = "gentle.log('n ' + JSON.stringify(gentle.storage.get('n') ?? null));";
    install(root, "gone", &manifest("gone", ""), code);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("gone", cx)));
    logged(&registry, "gone", "n null", cx);
    assert!(!data.exists());
    let logs = view(&registry, "gone", cx).unwrap().logs;
    assert!(!logs.iter().any(|l| l == KEPT_STORAGE), "{logs:?}");
    end_all(&registry, cx);
}

const KEPT_STORAGE: &str = "its storage may hold data from the extension with this id that was removed: it could not be deleted";

/// When the storage of a removed extension can be neither moved nor deleted,
/// nor its deletion recorded for the next start, one added again under that
/// id is told in its own log that it may be seeing it.
#[cfg(unix)]
#[gpui::test]
fn a_start_over_storage_that_could_not_be_deleted_says_so_in_its_log(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("host-storage-kept");
    let root = scratch.path();
    let data = root.join("user-extension-data").join("gone");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    // A file where the removal area goes: nothing can be moved into it.
    std::fs::write(root.join("user-extension-data").join(".removed"), "").unwrap();
    let mode = |m| std::fs::set_permissions(&data, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    if std::fs::write(data.join("probe"), "").is_ok() {
        mode(0o755);
        eprintln!("skipped: this user writes into read-only folders");
        return;
    }
    let (registry, cx) = setup(cx, root);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    let code = "gentle.log('n ' + JSON.stringify(gentle.storage.get('n') ?? null));";
    install(root, "gone", &manifest("gone", ""), code);
    enable(&registry, "gone", cx);
    logged(&registry, "gone", "n 1", cx);
    let logs = view(&registry, "gone", cx).unwrap().logs;
    mode(0o755);
    end_all(&registry, cx);
    assert!(logs.iter().any(|l| l == KEPT_STORAGE), "{logs:?}");
}

/// What an earlier run moved aside to delete and didn't finish deleting is
/// deleted at start; the extensions' storage stays.
#[gpui::test]
fn leftovers_of_removing_are_deleted_at_start(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-removed-leftovers");
    let root = scratch.path();
    let data = root.join("user-extension-data");
    let leftover = data.join(".removed").join("gone-1");
    std::fs::create_dir_all(&leftover).unwrap();
    std::fs::write(leftover.join("storage.json"), "{}").unwrap();
    std::fs::create_dir_all(data.join("keep")).unwrap();
    std::fs::write(data.join("keep").join("storage.json"), "{}").unwrap();
    let (_registry, cx) = setup(cx, root);
    wait(cx, "the leftover deleted", |_| !leftover.exists());
    assert!(data.join("keep").join("storage.json").exists());
}

/// The app ends while a removed extension's thread is stuck: the next start
/// deletes its storage before anything runs, so a package added again under
/// that id starts empty, and what it then stores stays.
#[gpui::test]
fn a_storage_deletion_pending_when_the_app_ends_is_done_at_the_next_start(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-quit-pending-deletion");
    let root = scratch.path();
    install(root, "gone", &manifest("gone", ""), "gentle.log('old');");
    let data = root.join("user-extension-data").join("gone");
    let pending = root.join("user-extension-data/.removed/gone.pending");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":1}"#).unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "gone", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "gone", cx);

    let held = hold(&data);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("gone", cx)));
    assert_eq!(removed, Ok(()));
    let code = "
        gentle.log('n ' + JSON.stringify(gentle.storage.get('n') ?? null));
        gentle.storage.set('fresh', 1);";
    install(root, "gone", &manifest("gone", ""), code);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("gone", cx)));
    wait(cx, "enabled", |_| {
        saved(root, "gone")["enabled"] == json!(true)
    });
    cx.update(|_, cx| {
        registry.update(cx, |r, cx| {
            r.stop_all(cx);
        })
    });
    assert!(data.join("storage.json").exists());

    // The next run over the same folders. The first one's thread stays held,
    // so that run does nothing more.
    let next = cx.update(|_, cx| {
        super::init_at(root, Instant::now(), cx);
        super::registry(cx).expect("initialized")
    });
    logged(&next, "gone", "n null", cx);
    assert!(!pending.exists());
    wait(cx, "its new storage saved", |_| {
        std::fs::read_to_string(data.join("storage.json")).is_ok_and(|t| t == r#"{"fresh":1}"#)
    });
    drop(held);
    end_all(&next, cx);
}

/// A pending deletion whose name isn't an extension id deletes nothing.
#[gpui::test]
fn a_pending_deletion_with_an_invalid_id_deletes_nothing(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-pending-invalid");
    let root = scratch.path();
    let data = root.join("user-extension-data");
    let removed = data.join(".removed");
    std::fs::create_dir_all(removed.join("old-1")).unwrap();
    for id in ["", ".", "..", "Keep", "a--b"] {
        std::fs::write(removed.join(format!("{id}.pending")), "").unwrap();
    }
    for id in ["Keep", "a--b"] {
        std::fs::create_dir_all(data.join(id)).unwrap();
        std::fs::write(data.join(id).join("storage.json"), "{}").unwrap();
    }
    let package = install(root, "other", &manifest("other", ""), "");
    let (_registry, cx) = setup(cx, root);
    wait(cx, "the leftover deleted", |_| {
        !removed.join("old-1").exists()
    });
    for id in ["Keep", "a--b"] {
        assert!(data.join(id).join("storage.json").exists(), "{id}");
    }
    assert!(package.join("main.js").exists());
}

/// Packages `ext-01`, `ext-02`… in data folder `root`: each logs `started`
/// and stores `n`.
fn install_many(root: &Path, count: usize) -> Vec<String> {
    (1..=count)
        .map(|n| {
            let id = format!("ext-{n:02}");
            let code = "gentle.log('started'); gentle.storage.set('n', 1);";
            install(root, &id, &manifest(&id, ""), code);
            id
        })
        .collect()
}

fn running(registry: &Entity<Registry>, ids: &[String], cx: &mut VisualTestContext) -> bool {
    ids.iter()
        .all(|id| state(registry, id, cx) == Some(PackageState::Running))
}

/// At start, with 17 enabled, the first 16 by id run and the last shows as
/// not started because of the limit, still enabled; a reload doesn't start
/// it; once one is turned off, enabling it starts it.
#[gpui::test]
fn at_start_the_first_16_by_id_run_and_the_rest_wait_for_room(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-limit-start");
    let root = scratch.path();
    let ids = install_many(root, 17);
    let all: Vec<&str> = ids.iter().map(String::as_str).collect();
    enable_in_settings(root, &all);
    let entry = saved(root, "ext-17");
    let (registry, cx) = setup(cx, root);
    wait(cx, "16 running and 1 over the limit", |cx| {
        running(&registry, &ids[..16], cx)
            && state(&registry, "ext-17", cx) == Some(PackageState::OverLimit)
    });
    logged(&registry, "ext-16", "started", cx);

    // The scan runs on the app's tasks, which `draw` runs; a start would
    // show as running.
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    draw(cx);
    assert_eq!(
        state(&registry, "ext-17", cx),
        Some(PackageState::OverLimit)
    );
    let view17 = view(&registry, "ext-17", cx).unwrap();
    assert!(view17.logs.is_empty(), "{:?}", view17.logs);
    assert!(!view17.refused);
    assert_eq!(saved(root, "ext-17"), entry);
    assert!(!root.join("user-extension-data").join("ext-17").exists());

    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("ext-01", cx)));
    wait(cx, "ext-01's thread ended", |cx| live(&registry, cx) == 15);
    enable(&registry, "ext-17", cx);
    logged(&registry, "ext-17", "started", cx);
    assert_eq!(saved(root, "ext-17")["enabled"], json!(true));
    end_all(&registry, cx);
}

/// Threads still ending count toward the limit: with 16 turned off but
/// their threads alive, enabling 16 others is refused and changes nothing
/// about them; no more than 16 threads live.
#[gpui::test]
fn threads_still_ending_count_toward_the_limit(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-limit-ending");
    let root = scratch.path();
    let ids = install_many(root, 32);
    let first: Vec<&str> = ids[..16].iter().map(String::as_str).collect();
    enable_in_settings(root, &first);
    let (registry, cx) = setup(cx, root);
    wait(cx, "16 running", |cx| running(&registry, &ids[..16], cx));
    let data = root.join("user-extension-data");
    let held: Vec<_> = ids[..16].iter().map(|id| hold(&data.join(id))).collect();
    for id in &ids[..16] {
        cx.update(|_, cx| registry.update(cx, |r, cx| r.disable(id, cx)));
    }
    draw(cx);
    assert_eq!(live(&registry, cx), 16);

    for id in &ids[16..] {
        cx.update(|_, cx| registry.update(cx, |r, cx| r.enable(id, cx)));
        wait(cx, "refused", |cx| view(&registry, id, cx).unwrap().refused);
        assert_eq!(state(&registry, id, cx), Some(PackageState::Off));
        assert_eq!(saved(root, id), Value::Null);
        assert!(!data.join(id).exists());
    }
    assert_eq!(live(&registry, cx), 16);

    drop(held);
    wait(cx, "their threads ended", |cx| live(&registry, cx) == 0);
    enable(&registry, &ids[16], cx);
    end_all(&registry, cx);
}

/// At a reload, an enabled extension whose thread hasn't ended keeps the
/// slot that thread holds: it starts once the thread ends, and no other
/// starts in its place.
#[gpui::test]
fn at_reload_one_whose_thread_has_not_ended_keeps_its_slot(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-limit-reload-own-slot");
    let root = scratch.path();
    let ids = install_many(root, 17);
    let all: Vec<&str> = ids.iter().map(String::as_str).collect();
    enable_in_settings(root, &all);
    let (registry, cx) = setup(cx, root);
    wait(cx, "16 running and 1 over the limit", |cx| {
        running(&registry, &ids[..16], cx)
            && state(&registry, "ext-17", cx) == Some(PackageState::OverLimit)
    });

    let main = root.join("user-extensions/ext-02/main.js");
    let code = std::fs::read_to_string(&main).unwrap();
    let held = hold(&root.join("user-extension-data").join("ext-02"));
    std::fs::write(&main, "gentle.log('changed');").unwrap();
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    wait_state(&registry, "ext-02", "changed", cx, |s| {
        *s == PackageState::Changed
    });
    cx.executor().advance_clock(STOP_WAIT);
    wait_state(&registry, "ext-02", "not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    std::fs::write(&main, code).unwrap();
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    draw(cx);
    assert_eq!(
        state(&registry, "ext-17", cx),
        Some(PackageState::OverLimit)
    );
    assert_eq!(live(&registry, cx), 16);

    drop(held);
    wait_state(&registry, "ext-02", "a fresh runtime", cx, |s| {
        *s == PackageState::Running
    });
    logged(&registry, "ext-02", "started", cx);
    assert_eq!(
        state(&registry, "ext-17", cx),
        Some(PackageState::OverLimit)
    );
    assert_eq!(live(&registry, cx), 16);
    end_all(&registry, cx);
}

/// With 16 active, enabling a 17th is refused and changes nothing about it:
/// not saved, not started, its storage as it was. Enabling one already
/// running still works. A thread that didn't stop counts as active.
#[gpui::test]
fn enabling_a_17th_is_refused_and_changes_nothing(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-limit-enable");
    let root = scratch.path();
    let ids = install_many(root, 17);
    let first: Vec<&str> = ids[..16].iter().map(String::as_str).collect();
    enable_in_settings(root, &first);
    let data = root.join("user-extension-data").join("ext-17");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":0}"#).unwrap();
    let (registry, cx) = setup(cx, root);
    wait(cx, "16 running", |cx| {
        running(&registry, &ids[..16], cx)
            && state(&registry, "ext-17", cx) == Some(PackageState::Off)
    });
    let refused = |cx: &mut VisualTestContext| view(&registry, "ext-17", cx).unwrap().refused;
    // Called once the refusal shows: enabling decides at once, and a start
    // would show as running.
    let unchanged = |cx: &mut VisualTestContext| {
        assert_eq!(state(&registry, "ext-17", cx), Some(PackageState::Off));
        assert_eq!(saved(root, "ext-17"), Value::Null);
        assert_eq!(
            std::fs::read_to_string(data.join("storage.json")).unwrap(),
            r#"{"n":0}"#
        );
        assert!(view(&registry, "ext-17", cx).unwrap().logs.is_empty());
    };

    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("ext-17", cx)));
    wait(cx, "refused", refused);
    unchanged(cx);
    assert!(!view(&registry, "ext-01", cx).unwrap().refused);

    // One already running is enabled again as before.
    enable(&registry, "ext-01", cx);
    assert!(!view(&registry, "ext-01", cx).unwrap().refused);

    // A thread that didn't stop still counts.
    let held = hold(&root.join("user-extension-data").join("ext-02"));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("ext-02", cx)));
    assert!(!refused(cx), "turning one off clears the refusal");
    cx.executor().advance_clock(STOP_WAIT);
    wait_state(&registry, "ext-02", "not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("ext-17", cx)));
    wait(cx, "refused again", refused);
    unchanged(cx);

    drop(held);
    wait_state(&registry, "ext-02", "ended", cx, |s| {
        *s == PackageState::Off
    });
    enable(&registry, "ext-17", cx);
    logged(&registry, "ext-17", "started", cx);
    assert_eq!(saved(root, "ext-17")["enabled"], json!(true));
    assert!(!refused(cx));
    end_all(&registry, cx);
}

/// Turning the 16 active extensions off and on again, three times while
/// their threads don't end, is never refused and never has more than 16
/// threads; a 17th is still refused and changes nothing. Once the threads
/// end, the 16 run again.
#[gpui::test]
fn burst_disable_enable_at_the_limit(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-limit-burst");
    let root = scratch.path();
    let ids = install_many(root, 17);
    let first: Vec<&str> = ids[..16].iter().map(String::as_str).collect();
    enable_in_settings(root, &first);
    let (registry, cx) = setup(cx, root);
    wait(cx, "16 running", |cx| running(&registry, &ids[..16], cx));
    let data = root.join("user-extension-data");
    let held: Vec<_> = ids[..16].iter().map(|id| hold(&data.join(id))).collect();

    for _ in 0..3 {
        for id in &ids[..16] {
            cx.update(|_, cx| registry.update(cx, |r, cx| r.disable(id, cx)));
        }
        draw(cx);
        assert_eq!(live(&registry, cx), 16);
        for id in &ids[..16] {
            cx.update(|_, cx| registry.update(cx, |r, cx| r.enable(id, cx)));
        }
        // A refused one isn't saved as enabled.
        wait(cx, "the 16 enabled again", |_| {
            ids[..16]
                .iter()
                .all(|id| saved(root, id)["enabled"] == json!(true))
        });
        assert!(live(&registry, cx) <= 16);
    }

    let settings = std::fs::read(root.join("settings.json")).unwrap();
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("ext-17", cx)));
    wait(cx, "refused", |cx| {
        view(&registry, "ext-17", cx).unwrap().refused
    });
    assert_eq!(std::fs::read(root.join("settings.json")).unwrap(), settings);
    assert!(!data.join("ext-17").exists());
    assert_eq!(live(&registry, cx), 16);

    // Shown as not stopped until each held thread ends and its fresh
    // runtime starts.
    cx.executor().advance_clock(STOP_WAIT);
    wait(cx, "the 16 not stopped", |cx| {
        ids[..16]
            .iter()
            .all(|id| state(&registry, id, cx) == Some(PackageState::NotStopped))
    });
    drop(held);
    wait(cx, "the 16 running again", |cx| {
        running(&registry, &ids[..16], cx) && live(&registry, cx) == 16
    });
    end_all(&registry, cx);
}

/// Turning an extension whose thread doesn't end off and on, and reloading,
/// three times, starts exactly one fresh runtime once the thread ends.
#[gpui::test]
fn disable_enable_cycle_starts_exactly_one_runtime(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-cycle");
    let root = scratch.path();
    // Each runtime counts itself in its storage, saved as it stops.
    let code = "
        const runs = (gentle.storage.get('runs') ?? 0) + 1;
        gentle.storage.set('runs', runs);
        gentle.log('run ' + runs);";
    install(root, "cycle", &manifest("cycle", ""), code);
    let data = root.join("user-extension-data").join("cycle");
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "cycle", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "cycle", cx);
    logged(&registry, "cycle", "run 1", cx);

    let held = hold(&data);
    for _ in 0..3 {
        cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("cycle", cx)));
        cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("cycle", cx)));
        wait(cx, "enabled again", |_| {
            saved(root, "cycle")["enabled"] == json!(true)
        });
        cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
        draw(cx);
        assert_eq!(live(&registry, cx), 1);
    }

    drop(held);
    wait(cx, "a fresh runtime", |cx| {
        view(&registry, "cycle", cx).is_some_and(|p| p.logs == ["run 2"])
    });
    assert_eq!(state(&registry, "cycle", cx), Some(PackageState::Running));
    assert_eq!(live(&registry, cx), 1);

    // Stopped, it saves its count: one runtime ran after the first.
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("cycle", cx)));
    wait(cx, "its thread ended", |cx| live(&registry, cx) == 0);
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(data.join("storage.json")).unwrap()).unwrap();
    assert_eq!(stored, json!({ "runs": 2 }));
}

/// Removing an extension whose start waits for its thread to end cancels
/// that start: its storage is deleted once the thread ends, and nothing
/// starts.
#[gpui::test]
fn remove_cancels_pending_start_and_deletes(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-remove-pending-start");
    let root = scratch.path();
    let code = "gentle.storage.set('n', 1);";
    let package = install(root, "pend", &manifest("pend", ""), code);
    let data = root.join("user-extension-data").join("pend");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("storage.json"), r#"{"n":0}"#).unwrap();
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "pend", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "pend", cx);

    let held = hold(&data);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("pend", cx)));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("pend", cx)));
    wait(cx, "enabled again", |_| {
        saved(root, "pend")["enabled"] == json!(true)
    });
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("pend", cx)));
    assert_eq!(removed, Ok(()));
    draw(cx);
    assert!(!package.exists());
    assert!(data.join("storage.json").exists());
    assert_eq!(live(&registry, cx), 1);

    drop(held);
    wait(cx, "its thread ended and its storage deleted", |cx| {
        live(&registry, cx) == 0 && !data.exists()
    });
    // A start would run as the thread's end is handled, with the deletion,
    // and leave a live thread.
    draw(cx);
    assert_eq!(live(&registry, cx), 0);
    assert!(!data.exists());
    assert!(view(&registry, "pend", cx).is_none());
    assert_eq!(saved(root, "pend"), Value::Null);
}

/// Quitting drops a start that waits for a thread to end: once the thread
/// ends nothing starts, so quit has no fresh runtime left to wait for.
#[gpui::test]
fn stop_all_cancels_a_pending_start(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-quit-pending-start");
    let root = scratch.path();
    install(
        root,
        "pend",
        &manifest("pend", ""),
        "gentle.log('started');",
    );
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "pend", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "pend", cx);
    logged(&registry, "pend", "started", cx);

    let held = hold(&root.join("user-extension-data").join("pend"));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("pend", cx)));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable("pend", cx)));
    wait(cx, "enabled again", |_| {
        saved(root, "pend")["enabled"] == json!(true)
    });
    assert_eq!(live(&registry, cx), 1);
    let (alive, _) = cx.update(|_, cx| registry.update(cx, |r, cx| r.stop_all(cx)));
    assert_eq!(alive, 1);

    drop(held);
    // A start would run as the thread's end is handled, and leave a live
    // thread.
    wait(cx, "its thread ended and nothing started", |cx| {
        live(&registry, cx) == 0
    });
    draw(cx);
    assert_eq!(live(&registry, cx), 0);
}

/// A setting is checked against its declaration, saved and sent; the
/// interface language reaches every running extension.
#[gpui::test]
fn settings_and_the_language_reach_the_extension(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-settings");
    let root = scratch.path();
    let decls = r#", "settings": [
        { "id": "every", "type": "choice", "title": "Every", "choices": [20, 30], "default": 20 }
    ]"#;
    let code = "
        gentle.log('every ' + gentle.settings.every);
        gentle.on('settings', e => gentle.log('now ' + e.values.every));
        gentle.on('language', e => gentle.log('language ' + e.language));";
    install(root, "set", &manifest("set", decls), code);
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "set", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "set", cx);
    logged(&registry, "set", "every 20", cx);

    let set = |value: Value, key: &'static str, cx: &mut VisualTestContext| {
        cx.update(|_, cx| registry.update(cx, |r, cx| r.set_setting("set", key, value, cx)))
    };
    assert_eq!(set(json!(30), "every", cx), Ok(()));
    logged(&registry, "set", "now 30", cx);
    assert_eq!(saved(root, "set")["settings"], json!({ "every": 30 }));
    let shown = view(&registry, "set", cx).unwrap().settings;
    assert_eq!(shown[0].value, json!(30));

    assert_eq!(
        set(json!(45), "every", cx),
        Err("every: must be one of 20, 30".to_string())
    );
    assert_eq!(
        set(json!(1), "nope", cx),
        Err("unknown setting \"nope\"".to_string())
    );
    assert_eq!(saved(root, "set")["settings"], json!({ "every": 30 }));

    cx.update(|_, cx| language::use_for_test("es", cx));
    logged(&registry, "set", "language es", cx);
}

/// Escape closes the center notice, which took the keyboard when it
/// showed; the extension hears `dismissed`.
#[gpui::test]
fn escape_closes_the_center_notice(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-center");
    let root = scratch.path();
    let code = "
        gentle.notify({ id: 'big', title: 'Center', placement: 'center' });
        gentle.on('dismissed', e => gentle.log('dismissed ' + e.notice));";
    install(root, "mid", &manifest("mid", ""), code);
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "mid", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "mid", cx);
    wait(cx, "the center notice", |cx| {
        cx.debug_bounds("ext-notice-mid-big").is_some()
    });
    draw(cx);
    cx.simulate_keystrokes("escape");
    wait(cx, "the notice closed", |cx| {
        cx.debug_bounds("ext-notice-mid-big").is_none()
    });
    logged(&registry, "mid", "dismissed big", cx);
}

/// What the person does on a notice names the publication they acted on: an
/// event for one the extension replaced meanwhile never reaches it, a click
/// on a card already replaced leaves the new notice alone, and acting on the
/// new one arrives.
#[gpui::test]
fn events_name_the_publication_of_the_notice_acted_on(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-revisions");
    let root = scratch.path();
    let commands = r#", "commands": [
        { "id": "replace", "title": "Replace" }, { "id": "mark", "title": "Mark" }
    ]"#;
    let code = "
        const post = body => ['n', 'm'].forEach(id => gentle.notify({
            id, title: id, body, actions: [{ id: 'ok', label: 'OK' }] }));
        let marks = 0;
        gentle.on('command', e => e.id === 'mark' ? gentle.log('mark ' + ++marks) : post('new'));
        gentle.on('action', e => gentle.log('action ' + e.notice));
        gentle.on('dismissed', e => gentle.log('dismissed ' + e.notice));
        post('old');";
    install(root, "rev", &manifest("rev", commands), code);
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "rev", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "rev", cx);
    wait(cx, "the notices", |cx| {
        corner_bodies(&registry, cx) == ["old", "old"]
    });
    let (n, m) = (NoticeKey::new("rev", "n"), NoticeKey::new("rev", "m"));
    let revisions = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let notices = &registry.read(cx).notices;
            [&n, &m].map(|key| notices.revision(key).unwrap())
        })
    };
    let act = |[n_revision, m_revision]: [u64; 2], cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            registry.update(cx, |r, cx| {
                r.choose(&n, n_revision, "ok", cx);
                r.dismiss(&m, m_revision, cx);
            });
            super::run_command("rev", "mark", cx);
        });
    };

    // Acted on while the command that replaces both waits ahead.
    let old = revisions(cx);
    cx.update(|_, cx| super::run_command("rev", "replace", cx));
    act(old, cx);
    logged(&registry, "rev", "mark 1", cx);
    wait(cx, "the new notices", |cx| {
        corner_bodies(&registry, cx) == ["new", "new"]
    });
    assert_eq!(view(&registry, "rev", cx).unwrap().logs, ["mark 1"]);

    // Acted on a card drawn before its replacement came.
    assert_ne!(revisions(cx), old);
    act(old, cx);
    logged(&registry, "rev", "mark 2", cx);
    assert_eq!(corner_bodies(&registry, cx), ["new", "new"]);
    assert_eq!(
        view(&registry, "rev", cx).unwrap().logs,
        ["mark 1", "mark 2"]
    );

    // The new ones, through their cards.
    draw(cx);
    for (button, line) in [
        ("ext-notice-rev-n-action-ok", "action n"),
        ("ext-notice-rev-m-close", "dismissed m"),
    ] {
        let button = cx.debug_bounds(button).unwrap();
        cx.simulate_click(button.center(), Modifiers::none());
        logged(&registry, "rev", line, cx);
    }
    assert!(corner_bodies(&registry, cx).is_empty());
}

const PLAYER: &str = "
    gentle.canvas.draw((g, t) => { g.rect(0, 0, 10, 10, '#fff'); gentle.log('drew ' + g.moving); });
    gentle.on('command', () => gentle.overlay.play(MS));";

fn draws(registry: &Entity<Registry>, id: &str, cx: &mut VisualTestContext) -> usize {
    view(registry, id, cx).map_or(0, |p| {
        p.logs.iter().filter(|l| l.starts_with("drew")).count()
    })
}

/// One overlay plays at a time: another extension's waits, and plays once
/// the first ends.
#[gpui::test]
fn only_one_overlay_plays_at_a_time(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-overlays");
    let root = scratch.path();
    let commands = r#", "commands": [{ "id": "play", "title": "Play" }]"#;
    install(
        root,
        "first",
        &manifest("first", commands),
        &PLAYER.replace("MS", "400"),
    );
    install(
        root,
        "second",
        &manifest("second", commands),
        &PLAYER.replace("MS", "400"),
    );
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "second", "found", cx, |s| {
        *s == PackageState::Off
    });
    enable(&registry, "first", cx);
    enable(&registry, "second", cx);

    cx.update(|_, cx| super::run_command("first", "play", cx));
    wait(cx, "the first plays", |cx| {
        cx.update(|_, cx| registry.read(cx).playing().map(|(id, _)| id.to_string()))
            == Some("first".to_string())
    });
    cx.update(|_, cx| super::run_command("second", "play", cx));
    wait(cx, "the first draws", |cx| {
        draws(&registry, "first", cx) > 0
    });
    std::thread::sleep(100 * MS);
    draw(cx);
    assert_eq!(
        cx.update(|_, cx| registry.read(cx).playing().map(|(id, _)| id.to_string())),
        Some("first".to_string())
    );
    assert_eq!(draws(&registry, "second", cx), 0, "the second waits");

    // The first ends after its 400 ms (real time, as the pump measures it).
    // The pump's timer runs on the test clock: move it past the end too.
    std::thread::sleep(400 * MS);
    cx.executor().advance_clock(500 * MS);
    wait(cx, "the second plays and draws", |cx| {
        cx.update(|_, cx| registry.read(cx).playing().map(|(id, _)| id.to_string()))
            == Some("second".to_string())
            && draws(&registry, "second", cx) > 0
    });
}

/// While the window isn't focused the canvas draws one still frame and
/// then no more.
#[gpui::test]
fn the_overlay_rests_while_the_window_is_not_focused(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-rest");
    let root = scratch.path();
    let commands = r#", "commands": [{ "id": "play", "title": "Play" }]"#;
    install(
        root,
        "rest",
        &manifest("rest", commands),
        &PLAYER.replace("MS", "60000"),
    );
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "rest", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "rest", cx);
    cx.update(|_, cx| super::run_command("rest", "play", cx));
    wait(cx, "frames while focused", |cx| {
        view(&registry, "rest", cx)
            .is_some_and(|p| p.logs.iter().filter(|l| *l == "drew true").count() >= 3)
    });

    cx.deactivate_window();
    logged(&registry, "rest", "drew false", cx);
    let still = draws(&registry, "rest", cx);
    std::thread::sleep(300 * MS);
    draw(cx);
    assert_eq!(
        draws(&registry, "rest", cx),
        still,
        "no frames while it rests"
    );
}

/// A notice's timeout counts from when it shows; running out closes it as
/// `dismissed`.
#[gpui::test]
fn a_notice_closes_itself_after_its_timeout(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-timeout");
    let root = scratch.path();
    let code = "
        gentle.notify({ id: 'brief', title: 'Brief', timeoutMs: 100 });
        gentle.on('dismissed', e => gentle.log('dismissed ' + e.notice));";
    install(root, "brief", &manifest("brief", ""), code);
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "brief", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "brief", cx);
    wait(cx, "the notice", |cx| {
        cx.debug_bounds("ext-notice-brief-brief").is_some()
    });
    // The pump's timer runs on the test clock; the timeout on the real one.
    std::thread::sleep(150 * MS);
    cx.executor().advance_clock(200 * MS);
    wait(cx, "the notice timed out", |cx| {
        cx.debug_bounds("ext-notice-brief-brief").is_none()
    });
    logged(&registry, "brief", "dismissed brief", cx);
}

/// Painting an extension's frame over the draw budget three times within a
/// minute stops its overlay; the extension keeps running.
#[gpui::test]
fn three_slow_paints_stop_the_overlay_and_not_the_extension(cx: &mut TestAppContext) {
    let scratch = Scratch::new("host-slow-paint");
    let root = scratch.path();
    let commands = r#", "commands": [{ "id": "play", "title": "Play" }]"#;
    install(
        root,
        "slow",
        &manifest("slow", commands),
        &PLAYER.replace("MS", "60000"),
    );
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "slow", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "slow", cx);
    cx.update(|_, cx| super::run_command("slow", "play", cx));
    let playing = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| registry.read(cx).playing().map(|(id, _)| id.to_string()))
    };
    wait(cx, "the overlay plays", |cx| playing(cx).is_some());
    let paint = |took: Duration, cx: &mut VisualTestContext| {
        cx.update(|_, cx| registry.update(cx, |r, cx| r.painted("slow", took, cx)));
    };
    paint(20 * MS, cx);
    paint(20 * MS, cx);
    // Within the budget: not counted.
    paint(16 * MS, cx);
    assert_eq!(playing(cx), Some("slow".to_string()));
    paint(20 * MS, cx);
    assert_eq!(playing(cx), None);
    assert_eq!(state(&registry, "slow", cx), Some(PackageState::Running));
    logged(
        &registry,
        "slow",
        "the overlay was stopped: painting a frame took over 16 ms 3 times within 60 s (the last 20 ms)",
        cx,
    );
}

/// A save that fails while the extension stops shows in its log once its
/// thread has ended.
#[cfg(unix)]
#[gpui::test]
fn a_save_that_fails_on_disable_shows_in_the_log(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let scratch = Scratch::new("host-save-error");
    let root = scratch.path();
    install(
        root,
        "saver",
        &manifest("saver", ""),
        "gentle.storage.set('a', 1);",
    );
    let data = root.join("user-extension-data").join("saver");
    std::fs::create_dir_all(&data).unwrap();
    let mode = |m| std::fs::set_permissions(&data, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    if std::fs::write(data.join("probe"), "").is_ok() {
        mode(0o755);
        eprintln!("skipped: this user writes into read-only folders");
        return;
    }
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "saver", "found", cx, |s| *s == PackageState::Off);
    enable(&registry, "saver", cx);
    logged(&registry, "saver", "storage could not be saved", cx);
    let failures = |cx: &mut VisualTestContext| {
        view(&registry, "saver", cx).map_or(0, |p| {
            p.logs
                .iter()
                .filter(|l| l.starts_with("storage could not be saved"))
                .count()
        })
    };
    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("saver", cx)));
    let before = failures(cx);
    // The last try, on the way out, comes after the extension stopped.
    wait(cx, "the failure on disable", |cx| failures(cx) > before);
    mode(0o755);
}

// ── Paint cost of an extension frame (bench) ───────────────────────────

/// Paints its frames one per draw with the backdrop's painter, recording
/// how long each paint took.
struct Painter {
    frames: Vec<(Vec<f64>, Vec<f64>)>,
    at: usize,
    took: std::rc::Rc<std::cell::RefCell<Vec<Duration>>>,
}

impl Render for Painter {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (commands, points) = self.frames[self.at % self.frames.len()].clone();
        self.at += 1;
        let took = self.took.clone();
        div().size_full().child(
            gpui_kit::canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    let started = Instant::now();
                    crate::shared::backdrop::paint_frame(&commands, &points, bounds, window, cx);
                    took.borrow_mut().push(started.elapsed());
                },
            )
            .size_full(),
        )
    }
}

/// The costliest frame an extension may send, the `n`th of a run: every
/// cap reached, each frame with glow pictures and characters no frame
/// before it had (so every one misses its cache), long wide strokes (the
/// costliest path to build) and rectangles for the rest of the shapes.
fn worst_case_frame(n: usize) -> (Vec<f64>, Vec<f64>) {
    use super::runtime::{
        GLOW_KEYS_MAX, GLOWS_MAX, GLYPH_KEYS_MAX, GLYPHS_MAX, PATHS_MAX, POINTS_MAX,
    };
    use crate::shared::backdrop::{MAX_SHAPES, STRIDE};
    let mut commands = Vec::with_capacity(MAX_SHAPES * STRIDE);
    let mut points = Vec::with_capacity(POINTS_MAX * 2);
    let mut push = |c: [f64; STRIDE]| commands.extend(c);
    // Where shape `i` goes: rows of 1,000 across the window.
    let at = |i: usize| ((i % 1000) as f64, (i / 1000 * 10) as f64);
    for i in 0..GLOWS_MAX {
        let color = (0x10_2030 + n * GLOW_KEYS_MAX + i % GLOW_KEYS_MAX) as f64;
        push([4., at(i).0, at(i).1, 20., color, 0.5, 0., 0., 0., 0.]);
    }
    for i in 0..GLYPHS_MAX {
        let ch = (0x4e00 + (n * GLYPH_KEYS_MAX + i % GLYPH_KEYS_MAX) % 20_000) as f64;
        push([
            3.,
            at(i).0,
            at(i).1,
            13.,
            ch,
            0xff_ffff as f64,
            1.,
            0.,
            0.,
            0.,
        ]);
    }
    let per = POINTS_MAX / PATHS_MAX;
    for p in 0..PATHS_MAX {
        let start = points.len() / 2;
        for k in 0..per - 1 {
            let a = k as f64 / per as f64 * std::f64::consts::TAU;
            points.extend([
                600. + 500. * a.cos() + (p % 7) as f64,
                400. + 350. * (a * 3.).sin(),
            ]);
        }
        points.extend([f64::NAN, 1.]);
        push([
            7.,
            start as f64,
            per as f64,
            30.,
            0x00_ff00 as f64,
            0.5,
            0.,
            0.,
            0.,
            0.,
        ]);
    }
    for i in GLOWS_MAX + GLYPHS_MAX + PATHS_MAX..MAX_SHAPES {
        push([
            1.,
            at(i).0,
            at(i).1,
            3.,
            3.,
            0.,
            0x80_8080 as f64,
            1.,
            0.,
            0.,
        ]);
    }
    (commands, points)
}

/// Measures what the costliest allowed extension frame costs the UI thread
/// to paint, in a test window: the caps are chosen so it stays under ~8 ms.
/// Release only (`cargo test --release -p gentle-shell-gpui
/// worst_case_frame -- --ignored --nocapture`). The test window's text
/// system shapes nothing and its atlas uploads nothing, so new characters'
/// shaping and pictures' GPU uploads are not in the number: in the app,
/// `Registry::painted` measures the real paint and stops an overlay that
/// keeps going over 16 ms.
#[gpui::test]
#[ignore = "a release-mode measurement"]
fn worst_case_frame_at_the_caps_paints_within_8_ms(cx: &mut TestAppContext) {
    const FRAMES: usize = 100;
    let took = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let frames: Vec<_> = (0..FRAMES).map(worst_case_frame).collect();
    let painter = Painter {
        frames,
        at: 0,
        took: took.clone(),
    };
    let (_, cx) = cx.add_window_view(move |_, _| painter);
    for _ in 0..FRAMES {
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
    }
    let mut took = took.borrow().clone();
    took.sort();
    let (median, p95, max) = (
        took[took.len() / 2],
        took[took.len() * 95 / 100],
        took[took.len() - 1],
    );
    eprintln!(
        "worst-case extension frame: median {median:?}, p95 {p95:?}, max {max:?} ({} paints)",
        took.len()
    );
    assert!(p95 < 8 * MS, "p95 {p95:?}");
}

mod dev;

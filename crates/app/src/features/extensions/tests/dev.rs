//! Development mode: the packages of `user-extensions-dev/`, run after one
//! consent of their own and restarted as they are edited. The poll runs on
//! the test's clock.

use super::super::testing::{develop as write, settle};
use super::*;

const POLL: Duration = Duration::from_secs(1);
const RELOADED: &str = "reloaded: its files changed";
/// Logs how many times it ran, counted in its storage.
const COUNT: &str = "
    const n = (gentle.storage.get('n') ?? 0) + 1;
    gentle.storage.set('n', n);
    gentle.log('run ' + n);";

fn develop(root: &Path, id: &str, main: &str) -> PathBuf {
    write(root, id, &manifest(id, ""), main)
}

/// One second passes: one look at the folder.
fn poll(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(POLL);
    draw(cx);
}

fn set_dev(registry: &Entity<Registry>, on: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| registry.update(cx, |r, cx| r.set_dev_enabled(on, cx)));
    draw(cx);
}

/// Consents and lets the folder be read twice.
fn consent(registry: &Entity<Registry>, cx: &mut VisualTestContext) {
    set_dev(registry, true, cx);
    settle(cx);
}

fn setting(root: &Path) -> Value {
    themes::read_key(&root.join("settings.json"), "extensionsDev").unwrap_or(Value::Null)
}

fn logs(registry: &Entity<Registry>, id: &str, cx: &mut VisualTestContext) -> Vec<String> {
    view(registry, id, cx).map_or_else(Vec::new, |p| p.logs)
}

/// Without the consent nothing of the folder runs and nothing looks at it
/// (looking creates it), whatever the setting holds instead of a yes; an
/// installed package's consent doesn't stand in for it.
#[gpui::test]
fn nothing_runs_or_polls_without_the_development_consent(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-off");
    let root = scratch.path();
    install(root, "inst", &manifest("inst", ""), "gentle.log('ran');");
    enable_in_settings(root, &["inst"]);
    for odd in [json!(true), json!("yes"), json!({ "enabled": "true" })] {
        themes::write_key(&root.join("settings.json"), "extensionsDev", odd).unwrap();
        let dirs = super::super::registry::Dirs::new(root);
        cx.executor().allow_parking();
        cx.update(|cx| {
            language::use_for_test("en", cx);
            let registry = cx.new(|cx| Registry::new(dirs, Instant::now(), cx));
            assert!(!registry.read(cx).dev_enabled());
        });
    }
    let (registry, cx) = setup(cx, root);
    wait_state(&registry, "inst", "running", cx, |s| {
        *s == PackageState::Running
    });
    settle(cx);
    assert!(!cx.update(|_, cx| registry.read(cx).dev_enabled()));
    assert!(!root.join("user-extensions-dev").exists(), "it looked");

    develop(root, "mine", "gentle.log('ran');");
    settle(cx);
    assert!(view(&registry, "dev/mine", cx).is_none());
    assert_eq!(live(&registry, cx), 1);
    end_all(&registry, cx);
}

/// The consent runs what the folder holds and is saved; it doesn't enable
/// an installed package, and one that is enabled still stops when its
/// content changes.
#[gpui::test]
fn the_development_consent_never_applies_to_installed_packages(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-consent");
    let root = scratch.path();
    install(root, "off", &manifest("off", ""), "gentle.log('ran');");
    let on = install(root, "on", &manifest("on", ""), "gentle.log('ran');");
    enable_in_settings(root, &["on"]);
    develop(root, "mine", "gentle.log('mine ran');");
    let before = themes::read_key(&root.join("settings.json"), "extensions");
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);

    logged(&registry, "dev/mine", "mine ran", cx);
    let mine = view(&registry, "dev/mine", cx).unwrap();
    assert!(mine.dev);
    assert_eq!(mine.name, "mine name");
    assert_eq!(setting(root)["enabled"], json!(true));
    assert_eq!(state(&registry, "off", cx), Some(PackageState::Off));
    assert!(!view(&registry, "off", cx).unwrap().dev);

    std::fs::write(on.join("main.js"), "gentle.log('edited');").unwrap();
    settle(cx);
    assert!(logs(&registry, "on", cx).iter().all(|l| l != "edited"));
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    wait_state(&registry, "on", "changed", cx, |s| {
        *s == PackageState::Changed
    });
    assert_eq!(
        themes::read_key(&root.join("settings.json"), "extensions"),
        before,
        "the installed ones' consent"
    );
    end_all(&registry, cx);
}

/// An edit restarts that extension alone, with the new code, its storage
/// and a line in its log.
#[gpui::test]
fn an_edit_restarts_one_extension_with_its_storage(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-edit");
    let root = scratch.path();
    let dir = develop(root, "mine", COUNT);
    develop(root, "other", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);
    logged(&registry, "dev/other", "run 1", cx);
    assert!(!logs(&registry, "dev/mine", cx).contains(&RELOADED.to_string()));

    std::fs::write(dir.join("main.js"), format!("gentle.log('v2');{COUNT}")).unwrap();
    settle(cx);
    logged(&registry, "dev/mine", "run 2", cx);
    let mine = logs(&registry, "dev/mine", cx);
    assert!(mine.contains(&"v2".to_string()), "{mine:?}");
    assert_eq!(mine.iter().filter(|l| *l == RELOADED).count(), 1);
    settle(cx);
    assert_eq!(logs(&registry, "dev/other", cx), ["run 1"]);
    assert_eq!(live(&registry, cx), 2);
    end_all(&registry, cx);
    // Its storage is apart from the installed extensions'.
    let stored = root.join("user-extension-dev-data/mine/storage.json");
    let stored: Value = serde_json::from_str(&std::fs::read_to_string(stored).unwrap()).unwrap();
    assert_eq!(stored, json!({ "n": 2 }));
    assert!(!root.join("user-extension-data/mine").exists());
}

/// A restart waits for the old thread: it shows as not stopped meanwhile,
/// and what starts is the last code, once.
#[gpui::test]
fn a_restart_waits_for_a_thread_that_does_not_stop(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-stuck");
    let root = scratch.path();
    let dir = develop(root, "mine", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);

    let held = hold(&root.join("user-extension-dev-data").join("mine"));
    std::fs::write(dir.join("main.js"), format!("gentle.log('v2');{COUNT}")).unwrap();
    settle(cx);
    cx.executor().advance_clock(STOP_WAIT);
    wait_state(&registry, "dev/mine", "not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    // A broken save takes back the start that waited.
    std::fs::write(dir.join("extension.json"), "{").unwrap();
    settle(cx);
    std::fs::write(dir.join("extension.json"), manifest("mine", "")).unwrap();
    std::fs::write(dir.join("main.js"), format!("gentle.log('v3');{COUNT}")).unwrap();
    settle(cx);
    assert_eq!(live(&registry, cx), 1, "never two threads");

    drop(held);
    logged(&registry, "dev/mine", "run 2", cx);
    let mine = logs(&registry, "dev/mine", cx);
    assert!(mine.contains(&"v3".to_string()), "{mine:?}");
    assert!(!mine.contains(&"v2".to_string()), "{mine:?}");
    assert_eq!(live(&registry, cx), 1);
    end_all(&registry, cx);
}

/// A broken save stops a start that waited for the old thread: the code
/// that is no longer in the folder never runs.
#[gpui::test]
fn a_broken_save_drops_a_start_that_waited(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-stuck-broken");
    let root = scratch.path();
    let dir = develop(root, "mine", "gentle.log('v1');");
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "v1", cx);

    let held = hold(&root.join("user-extension-dev-data").join("mine"));
    std::fs::write(dir.join("main.js"), "gentle.log('v2');").unwrap();
    settle(cx);
    std::fs::write(dir.join("extension.json"), "{").unwrap();
    settle(cx);
    drop(held);
    wait(cx, "the old thread ended", |cx| live(&registry, cx) == 0);
    settle(cx);
    assert_eq!(live(&registry, cx), 0);
    assert!(matches!(
        state(&registry, "dev/mine", cx),
        Some(PackageState::Rejected(_))
    ));
}

/// Broken edits (a manifest that doesn't parse, code that doesn't compile)
/// show on the package and leave the others alone; the next good save runs.
#[gpui::test]
fn a_broken_edit_shows_its_problem_and_the_next_good_save_recovers(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-broken");
    let root = scratch.path();
    let dir = develop(root, "mine", COUNT);
    develop(root, "other", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);
    logged(&registry, "dev/other", "run 1", cx);

    std::fs::write(dir.join("extension.json"), r#"{ "api": 0, "#).unwrap();
    settle(cx);
    let Some(PackageState::Rejected(problems)) = state(&registry, "dev/mine", cx) else {
        panic!("{:?}", state(&registry, "dev/mine", cx));
    };
    assert_eq!(problems.len(), 1, "{problems:?}");
    wait(cx, "it stopped", |cx| live(&registry, cx) == 1);
    std::fs::write(dir.join("extension.json"), manifest("mine", "")).unwrap();
    settle(cx);
    logged(&registry, "dev/mine", "run 2", cx);

    std::fs::write(dir.join("main.js"), "gentle.log('half").unwrap();
    settle(cx);
    wait_state(
        &registry,
        "dev/mine",
        "its error",
        cx,
        |s| matches!(s, PackageState::Disabled(d) if d.reason == Reason::LoadError),
    );
    settle(cx);
    assert_eq!(live(&registry, cx), 1, "the same code isn't tried again");
    std::fs::write(dir.join("main.js"), COUNT).unwrap();
    settle(cx);
    logged(&registry, "dev/mine", "run 3", cx);
    assert_eq!(logs(&registry, "dev/other", cx), ["run 1"]);
    end_all(&registry, cx);
}

/// A save in several writes across polls restarts it once, with the whole.
#[gpui::test]
fn a_save_in_several_writes_restarts_once(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-writes");
    let root = scratch.path();
    let dir = develop(root, "mine", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);

    // Seen once each: a first part that would run, a manifest cut short,
    // and the manifest whole.
    let untouched = |cx: &mut VisualTestContext| {
        poll(cx);
        assert_eq!(
            state(&registry, "dev/mine", cx),
            Some(PackageState::Running)
        );
        std::thread::sleep(50 * MS);
        draw(cx);
        assert_eq!(logs(&registry, "dev/mine", cx), ["run 1"]);
    };
    std::fs::write(dir.join("main.js"), format!("{COUNT} // part")).unwrap();
    untouched(cx);
    std::fs::write(dir.join("extension.json"), "{").unwrap();
    untouched(cx);
    std::fs::write(dir.join("extension.json"), manifest("mine", "")).unwrap();
    untouched(cx);
    std::fs::write(dir.join("main.js"), format!("{COUNT} gentle.log('whole');")).unwrap();
    settle(cx);
    logged(&registry, "dev/mine", "whole", cx);
    settle(cx);
    let mine = logs(&registry, "dev/mine", cx);
    assert!(mine.contains(&"run 2".to_string()), "{mine:?}");
    end_all(&registry, cx);
}

/// Taking the consent back stops every development extension and the
/// polling, drops a start that waited, and leaves the installed ones alone.
#[gpui::test]
fn withdrawing_the_consent_stops_them_and_the_polling(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-withdraw");
    let root = scratch.path();
    install(root, "inst", &manifest("inst", ""), COUNT);
    enable_in_settings(root, &["inst"]);
    let dir = develop(root, "mine", COUNT);
    develop(root, "other", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);
    logged(&registry, "dev/other", "run 1", cx);
    logged(&registry, "inst", "run 1", cx);
    let held = hold(&root.join("user-extension-dev-data").join("mine"));
    std::fs::write(dir.join("main.js"), "gentle.log('v2');").unwrap();
    settle(cx);

    set_dev(&registry, false, cx);
    assert_eq!(setting(root)["enabled"], json!(false));
    assert!(view(&registry, "dev/mine", cx).is_none());
    assert!(view(&registry, "dev/other", cx).is_none());
    drop(held);
    wait(cx, "only the installed one", |cx| live(&registry, cx) == 1);
    std::fs::remove_dir_all(root.join("user-extensions-dev")).unwrap();
    settle(cx);
    assert!(!root.join("user-extensions-dev").exists(), "it looked");
    assert_eq!(live(&registry, cx), 1);
    assert_eq!(state(&registry, "inst", cx), Some(PackageState::Running));

    // Given again, it runs again, with its storage.
    develop(root, "mine", COUNT);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 2", cx);
    end_all(&registry, cx);
}

/// An id in both folders is the installed one's, whether it runs or not:
/// the other is listed with the reason, and runs once the id is free. They
/// never share storage.
#[gpui::test]
fn an_id_in_both_folders_is_the_installed_ones(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-collision");
    let root = scratch.path();
    develop(root, "same", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/same", "run 1", cx);

    install(root, "same", &manifest("same", ""), COUNT);
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    settle(cx);
    assert_eq!(
        state(&registry, "dev/same", cx),
        Some(PackageState::Rejected(vec![
            "an installed extension already has the id \"same\": remove it or change this one's"
                .into()
        ]))
    );
    assert_eq!(state(&registry, "same", cx), Some(PackageState::Off));
    wait(cx, "it stopped", |cx| live(&registry, cx) == 0);

    enable(&registry, "same", cx);
    logged(&registry, "same", "run 1", cx);
    let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove("same", cx)));
    assert_eq!(removed, Ok(()));
    settle(cx);
    logged(&registry, "dev/same", "run 2", cx);
    end_all(&registry, cx);
}

/// Both kinds share the 16 places: with 15 installed, one of two
/// development ones runs; the other starts once a place is free, and an
/// installed one is refused while they are all taken.
#[gpui::test]
fn both_kinds_share_the_limit(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-limit");
    let root = scratch.path();
    let ids = install_many(root, 16);
    let on: Vec<&str> = ids[..15].iter().map(String::as_str).collect();
    enable_in_settings(root, &on);
    develop(root, "a", "");
    develop(root, "b", "");
    let (registry, cx) = setup(cx, root);
    wait(cx, "15 running", |cx| running(&registry, &ids[..15], cx));
    consent(&registry, cx);
    assert_eq!(state(&registry, "dev/a", cx), Some(PackageState::Running));
    assert_eq!(state(&registry, "dev/b", cx), Some(PackageState::OverLimit));
    settle(cx);
    assert_eq!(live(&registry, cx), 16);

    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable(&ids[15], cx)));
    wait(cx, "refused", |cx| {
        view(&registry, &ids[15], cx).is_some_and(|p| p.refused)
    });

    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable(&ids[0], cx)));
    wait(cx, "a place", |cx| live(&registry, cx) == 15);
    poll(cx);
    assert_eq!(state(&registry, "dev/b", cx), Some(PackageState::Running));
    assert_eq!(live(&registry, cx), 16);
    end_all(&registry, cx);
}

/// The consent and the setting values survive a restart of the app; a
/// package taken out of the folder stops, and quitting ends the polling.
#[gpui::test]
fn the_consent_and_settings_survive_a_restart(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-restart");
    let root = scratch.path();
    let extra =
        r#", "settings": [{ "id": "loud", "title": "Loud", "type": "toggle", "default": false }]"#;
    themes::write_key(
        &root.join("settings.json"),
        "extensionsDev",
        json!({ "enabled": true, "settings": { "mine": { "loud": true }, "Bad Id": {} } }),
    )
    .unwrap();
    let dir = write(root, "mine", &manifest("mine", extra), COUNT);
    let (registry, cx) = setup(cx, root);
    assert!(cx.update(|_, cx| registry.read(cx).dev_enabled()));
    settle(cx);
    logged(&registry, "dev/mine", "run 1", cx);
    let loud = |cx: &mut VisualTestContext| {
        view(&registry, "dev/mine", cx).unwrap().settings[0]
            .value
            .clone()
    };
    assert_eq!(loud(cx), json!(true));
    let set = cx.update(|_, cx| {
        registry.update(cx, |r, cx| {
            r.set_setting("dev/mine", "loud", json!(false), cx)
        })
    });
    assert_eq!(set, Ok(()));
    assert_eq!(
        setting(root),
        json!({ "enabled": true, "settings": { "mine": { "loud": false } } })
    );
    assert_eq!(saved(root, "dev/mine"), Value::Null);

    std::fs::remove_dir_all(&dir).unwrap();
    settle(cx);
    assert!(view(&registry, "dev/mine", cx).is_none());
    wait(cx, "it stopped", |cx| live(&registry, cx) == 0);
    write(root, "mine", &manifest("mine", extra), COUNT);
    settle(cx);
    logged(&registry, "dev/mine", "run 2", cx);

    end_all(&registry, cx);
    develop(root, "late", "");
    settle(cx);
    assert_eq!(live(&registry, cx), 0);
    assert!(view(&registry, "dev/late", cx).is_none(), "still polling");
}

/// Removing, enabling or turning off by an id of the development folder, or
/// one that points into it, never deletes or changes the sources in it nor
/// saves anything as an installed extension's.
#[gpui::test]
fn entry_points_given_dev_ids_keep_the_sources(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-ids");
    let root = scratch.path();
    let dir = develop(root, "mine", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);
    let remove = |id: &str, cx: &mut VisualTestContext| {
        let removed = cx.update(|_, cx| registry.update(cx, |r, cx| r.remove(id, cx)));
        draw(cx);
        removed
    };
    for id in [
        "dev/mine",
        "dev/../mine",
        "../user-extensions-dev/mine",
        "dev\\mine",
        "dev/",
    ] {
        assert!(remove(id, cx).is_err(), "{id:?}");
        cx.update(|_, cx| registry.update(cx, |r, cx| r.enable(id, cx)));
    }
    // These name installed packages, which don't exist.
    assert_eq!(remove("mine", cx), Ok(()));
    assert_eq!(remove("dev", cx), Ok(()));
    settle(cx);
    assert_eq!(
        state(&registry, "dev/mine", cx),
        Some(PackageState::Running)
    );
    assert_eq!(live(&registry, cx), 1);

    cx.update(|_, cx| registry.update(cx, |r, cx| r.disable("dev/mine", cx)));
    wait(cx, "it stopped", |cx| live(&registry, cx) == 0);
    assert_eq!(std::fs::read_to_string(dir.join("main.js")).unwrap(), COUNT);
    assert_eq!(
        std::fs::read_to_string(dir.join("extension.json")).unwrap(),
        manifest("mine", "")
    );
    assert!(themes::read_key(&root.join("settings.json"), "extensions").is_none());
}

/// A content seen once and then back as it was, or a package missing from
/// one look, restarts nothing.
#[gpui::test]
fn a_flip_back_or_one_missed_look_does_not_restart(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-flip");
    let root = scratch.path();
    let dir = develop(root, "mine", COUNT);
    let (registry, cx) = setup(cx, root);
    consent(&registry, cx);
    logged(&registry, "dev/mine", "run 1", cx);

    std::fs::write(dir.join("main.js"), "gentle.log('other');").unwrap();
    poll(cx);
    std::fs::write(dir.join("main.js"), COUNT).unwrap();
    settle(cx);
    let away = root.join("away");
    std::fs::rename(&dir, &away).unwrap();
    poll(cx);
    std::fs::rename(&away, &dir).unwrap();
    settle(cx);
    // A restart would have logged by now.
    std::thread::sleep(50 * MS);
    draw(cx);
    assert_eq!(logs(&registry, "dev/mine", cx), ["run 1"]);
    end_all(&registry, cx);
}

/// Looks that find nothing new notify nothing, with a package in each state
/// that isn't running: rejected, disabled, not stopped with its next start
/// waiting, and without a place.
#[gpui::test]
fn nothing_notifies_while_nothing_changes(cx: &mut TestAppContext) {
    let scratch = Scratch::new("dev-quiet");
    let root = scratch.path();
    let ids = install_many(root, 14);
    let on: Vec<&str> = ids.iter().map(String::as_str).collect();
    enable_in_settings(root, &on);
    write(root, "bad", "{", "");
    develop(root, "a-throws", "throw new Error('x');");
    develop(root, "ok", "");
    let stuck = develop(root, "stuck", "gentle.log('v1');");
    develop(root, "zz", "");
    let (registry, cx) = setup(cx, root);
    wait(cx, "14 running", |cx| running(&registry, &ids, cx));
    for id in &ids {
        logged(&registry, id, "started", cx);
    }
    consent(&registry, cx);
    // Its place goes to `stuck`.
    wait(cx, "one threw", |cx| live(&registry, cx) == 15);
    settle(cx);
    logged(&registry, "dev/stuck", "v1", cx);
    let held = hold(&root.join("user-extension-dev-data").join("stuck"));
    std::fs::write(stuck.join("main.js"), "gentle.log('v2');").unwrap();
    settle(cx);
    cx.executor().advance_clock(STOP_WAIT);
    wait_state(&registry, "dev/stuck", "not stopped", cx, |s| {
        *s == PackageState::NotStopped
    });
    assert!(matches!(
        state(&registry, "dev/bad", cx),
        Some(PackageState::Rejected(_))
    ));
    assert!(matches!(
        state(&registry, "dev/a-throws", cx),
        Some(PackageState::Disabled(_))
    ));
    assert_eq!(
        state(&registry, "dev/zz", cx),
        Some(PackageState::OverLimit)
    );

    let changes = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = changes.clone();
    let _watch = cx.update(|_, cx| cx.observe(&registry, move |_, _| seen.set(seen.get() + 1)));
    for _ in 0..5 {
        settle(cx);
    }
    assert_eq!(changes.get(), 0);
    drop(held);
    end_all(&registry, cx);
}

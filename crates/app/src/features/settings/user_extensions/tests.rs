//! The app extensions' part of Configuration › Extensions in a test window:
//! real runtimes over a temporary data folder.

use std::path::Path;

use gentle_core::extensions::lifecycle::STOP_WAIT;
use gpui_kit::{Entity, Modifiers, TestAppContext, VisualTestContext, px, size};
use serde_json::{Value, json};

use super::UserExtensions;
use crate::features::extensions::registry::{PackageState, Registry};
use crate::features::extensions::saved::Reason;
use crate::features::extensions::testing::{
    Scratch, develop, enable_in_settings, hold, init, install, settle, state, wait,
};
use crate::shared::themes;

fn manifest(id: &str, extra: &str) -> String {
    format!(r#"{{ "api": 0, "id": "{id}", "name": "{id} name", "version": "1.0.0" {extra} }}"#)
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
) -> (
    Entity<Registry>,
    Entity<UserExtensions>,
    &'a mut VisualTestContext,
) {
    let registry = init(cx, root);
    let (page, cx) = cx.add_window_view(|_, cx| UserExtensions::new(cx));
    cx.simulate_resize(size(px(960.), px(2400.)));
    (registry, page, cx)
}

fn drawn(cx: &mut VisualTestContext, selector: &'static str) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = cx.debug_bounds(selector).expect(selector).center();
    cx.simulate_click(at, Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = window.draw(cx);
    });
}

fn enable(registry: &Entity<Registry>, id: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| registry.update(cx, |r, cx| r.enable(id, cx)));
}

fn saved(root: &Path, id: &str) -> Value {
    themes::read_key(&root.join("settings.json"), "extensions")
        .and_then(|v| v.get(id).cloned())
        .unwrap_or(Value::Null)
}

/// Every state shows as its chip; a disabled package's details give the
/// reason, a rejected one's list the author's problems as written, and
/// enabling a changed one says why it asks again.
#[gpui::test]
fn packages_show_in_each_state(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-states");
    let root = scratch.path();
    install(root, "on", &manifest("on", ""), "gentle.log('hi');");
    install(root, "off", &manifest("off", ""), "");
    install(
        root,
        "broken",
        &manifest("broken", ""),
        "throw new Error('boom');",
    );
    let edited = install(root, "edited", &manifest("edited", ""), "");
    install(
        root,
        "bad",
        r#"{ "api": 0, "id": "bad", "version": "1" }"#,
        "",
    );
    let (registry, page, cx) = open(cx, root);
    wait(cx, "listed", |cx| state(&registry, "bad", cx).is_some());
    for id in ["on", "broken", "edited"] {
        enable(&registry, id, cx);
    }
    wait(cx, "enabled", |cx| {
        state(&registry, "on", cx) == Some(PackageState::Running)
            && state(&registry, "edited", cx) == Some(PackageState::Running)
            && matches!(
                state(&registry, "broken", cx),
                Some(PackageState::Disabled(d)) if d.reason == Reason::LoadError
            )
    });
    std::fs::write(edited.join("main.js"), "gentle.log('v2');").unwrap();
    cx.update(|_, cx| registry.update(cx, |r, cx| r.reload(cx)));
    wait(cx, "changed", |cx| {
        state(&registry, "edited", cx) == Some(PackageState::Changed)
    });
    assert_eq!(
        state(&registry, "bad", cx),
        Some(PackageState::Rejected(vec!["name: missing".into()]))
    );

    for chip in [
        "user-extension-state-on:Running",
        "user-extension-state-off:Off",
        "user-extension-state-broken:Disabled: its code failed to start",
        "user-extension-state-edited:Changed since you enabled it",
        "user-extension-state-bad:Can't load",
    ] {
        assert!(drawn(cx, chip), "{chip}");
    }
    assert!(!drawn(cx, "user-extensions-empty"));

    assert!(!drawn(cx, "user-extension-reason-broken"));
    click(cx, "user-extension-details-broken");
    assert!(
        drawn(cx, "user-extension-reason-broken"),
        "why, in its details"
    );

    click(cx, "user-extension-details-bad");
    assert!(drawn(cx, "user-extension-problem-bad:name: missing"));
    // It can't be enabled.
    click(cx, "user-extension-toggle-bad");
    assert!(cx.update(|_, cx| page.read(cx).confirm.is_none()));

    click(cx, "user-extension-toggle-edited");
    assert!(drawn(
        cx,
        "user-extension-question-edited:Enable edited name?"
    ));
    assert!(drawn(cx, "user-extension-changed-edited"));
}

/// The switch enables only after the question that names the extension
/// is answered; Cancel leaves it off; turning it off asks nothing; Remove
/// asks, then deletes its folder.
#[gpui::test]
fn enabling_goes_through_the_confirmation(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-enable");
    let root = scratch.path();
    let dir = install(root, "hello", &manifest("hello", ""), "");
    let (registry, _page, cx) = open(cx, root);
    wait(cx, "found", |cx| {
        state(&registry, "hello", cx) == Some(PackageState::Off)
    });

    click(cx, "user-extension-toggle-hello");
    assert!(drawn(
        cx,
        "user-extension-question-hello:Enable hello name?"
    ));
    assert!(!drawn(cx, "user-extension-changed-hello"));
    std::thread::sleep(std::time::Duration::from_millis(100));
    wait(cx, "nothing yet", |_| true);
    assert_eq!(state(&registry, "hello", cx), Some(PackageState::Off));
    assert_eq!(saved(root, "hello"), Value::Null);

    click(cx, "user-extension-cancel-hello");
    assert!(!drawn(
        cx,
        "user-extension-question-hello:Enable hello name?"
    ));
    assert_eq!(state(&registry, "hello", cx), Some(PackageState::Off));

    click(cx, "user-extension-toggle-hello");
    click(cx, "user-extension-confirm-enable-hello");
    wait(cx, "running", |cx| {
        state(&registry, "hello", cx) == Some(PackageState::Running)
    });
    assert_eq!(saved(root, "hello")["enabled"], json!(true));

    click(cx, "user-extension-toggle-hello");
    assert_eq!(state(&registry, "hello", cx), Some(PackageState::Off));
    assert_eq!(saved(root, "hello")["enabled"], json!(false));

    click(cx, "user-extension-remove-hello");
    assert!(drawn(
        cx,
        "user-extension-question-hello:Remove hello name?"
    ));
    assert!(dir.exists());
    click(cx, "user-extension-confirm-remove-hello");
    wait(cx, "removed", |cx| {
        !dir.exists() && state(&registry, "hello", cx).is_none()
    });
    assert!(drawn(cx, "user-extensions-empty"));
}

/// A choice shows its labels; a change is saved and reaches the running
/// extension; a value its declaration refuses shows why and keeps the last.
#[gpui::test]
fn a_choice_setting_is_saved_and_reaches_the_extension(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-choice");
    let root = scratch.path();
    let decls = r#", "settings": [
        { "id": "every", "type": "choice", "title": "Every", "choices": [20, 30, 60],
          "labels": ["20 min", "30 min", { "en": "1 hour", "es": "1 hora" }], "default": 60 }
    ]"#;
    let code = "gentle.on('settings', e => gentle.log('now ' + e.values.every));";
    install(root, "set", &manifest("set", decls), code);
    let (registry, page, cx) = open(cx, root);
    wait(cx, "found", |cx| state(&registry, "set", cx).is_some());
    enable(&registry, "set", cx);
    wait(cx, "running", |cx| {
        state(&registry, "set", cx) == Some(PackageState::Running)
    });
    click(cx, "user-extension-details-set");
    assert!(drawn(cx, "user-extension-setting-set-every:1 hour"));

    // What choosing "30 min" in its menu does.
    page.update(cx, |page, cx| page.set("set", "every", json!(30), cx));
    let logs = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            registry
                .read(cx)
                .list(cx)
                .into_iter()
                .find(|p| p.id == "set")
                .map(|p| p.logs)
                .unwrap_or_default()
        })
    };
    wait(cx, "the extension told", |cx| {
        logs(cx).iter().any(|l| l == "now 30")
    });
    assert_eq!(saved(root, "set")["settings"], json!({ "every": 30 }));
    assert!(drawn(cx, "user-extension-setting-set-every:30 min"));

    page.update(cx, |page, cx| page.set("set", "every", json!(45), cx));
    wait(cx, "drawn", |_| true);
    assert!(drawn(
        cx,
        "remote-error-detail:Not saved: every: must be one of 20, 30, 60"
    ));
    assert_eq!(saved(root, "set")["settings"], json!({ "every": 30 }));
    assert!(drawn(cx, "user-extension-setting-set-every:30 min"));
}

/// With 17 enabled, the one past the limit shows as not started, and
/// enabling it shows why it was refused; an extension whose thread didn't
/// end after it was turned off shows as not stopped.
#[gpui::test]
fn the_limit_and_a_thread_that_does_not_stop_show_on_the_page(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-limit");
    let root = scratch.path();
    let ids: Vec<String> = (1..=17).map(|n| format!("ext-{n:02}")).collect();
    for id in &ids {
        install(root, id, &manifest(id, ""), "");
    }
    let all: Vec<&str> = ids.iter().map(String::as_str).collect();
    enable_in_settings(root, &all);
    let (registry, _page, cx) = open(cx, root);
    wait(cx, "16 running", |cx| {
        state(&registry, "ext-16", cx) == Some(PackageState::Running)
            && state(&registry, "ext-17", cx) == Some(PackageState::OverLimit)
    });
    wait(cx, "the chip", |cx| {
        drawn(
            cx,
            "user-extension-state-ext-17:Not started: 16 already running",
        )
    });

    click(cx, "user-extension-toggle-ext-17");
    click(cx, "user-extension-confirm-enable-ext-17");
    wait(cx, "the refusal", |cx| {
        drawn(
            cx,
            "remote-error-detail:Not enabled: at most 16 extensions can run at once. Turn another one off first.",
        )
    });

    let _held = hold(&root.join("user-extension-data").join("ext-01"));
    click(cx, "user-extension-toggle-ext-01");
    cx.executor().advance_clock(STOP_WAIT);
    wait(cx, "the chip", |cx| {
        drawn(
            cx,
            "user-extension-state-ext-01:Not stopped: restart the app",
        )
    });
}

/// With no packages: one line, the folder and the guide.
#[gpui::test]
fn an_empty_folder_says_so(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-empty");
    let (_, _, cx) = open(cx, scratch.path());
    wait(cx, "drawn", |cx| drawn(cx, "user-extensions-empty"));
    assert!(drawn(cx, "user-extensions-folder"));
}

/// Development mode is off until its own question is answered yes; then
/// its packages show marked, with no switch to enable them and no Remove
/// (it would delete the author's sources). Turning it off asks nothing.
#[gpui::test]
fn development_mode_asks_once_and_marks_its_packages(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-dev");
    let root = scratch.path();
    install(root, "inst", &manifest("inst", ""), "");
    let dir = develop(root, "mine", &manifest("mine", ""), "");
    let (registry, _page, cx) = open(cx, root);
    wait(cx, "found", |cx| state(&registry, "inst", cx).is_some());
    let on = |cx: &mut VisualTestContext| cx.update(|_, cx| registry.read(cx).dev_enabled());
    assert!(!drawn(cx, "user-extensions-dev-folder"));

    click(cx, "user-extensions-dev-toggle");
    assert!(drawn(
        cx,
        "user-extension-question-dev:Turn on development mode?"
    ));
    assert!(!on(cx));
    click(cx, "user-extension-cancel-dev");
    assert!(!drawn(cx, "user-extension-confirm-enable-dev"));
    assert!(!on(cx));

    click(cx, "user-extensions-dev-toggle");
    click(cx, "user-extension-confirm-enable-dev");
    assert!(on(cx));
    settle(cx);
    wait(cx, "running", |cx| {
        state(&registry, "dev/mine", cx) == Some(PackageState::Running)
    });
    assert!(drawn(cx, "user-extensions-dev-folder"));
    assert!(drawn(cx, "user-extension-state-dev/mine:Running"));
    assert!(drawn(cx, "user-extension-dev-dev/mine"));
    assert!(drawn(cx, "user-extension-details-dev/mine"));
    assert!(!drawn(cx, "user-extension-toggle-dev/mine"));
    assert!(!drawn(cx, "user-extension-remove-dev/mine"));
    // The installed one is as it was.
    assert_eq!(state(&registry, "inst", cx), Some(PackageState::Off));
    assert!(drawn(cx, "user-extension-toggle-inst"));
    assert!(drawn(cx, "user-extension-remove-inst"));
    assert!(!drawn(cx, "user-extension-dev-inst"));

    std::fs::write(dir.join("extension.json"), manifest("other", "")).unwrap();
    settle(cx);
    wait(cx, "rejected", |cx| {
        drawn(cx, "user-extension-state-dev/mine:Can't load")
    });

    click(cx, "user-extensions-dev-toggle");
    assert!(!on(cx));
    assert!(!drawn(cx, "user-extension-details-dev/mine"));
    assert!(dir.exists());
}

/// Turning development mode off when the settings can't be saved stops its
/// extensions all the same, and the page says that it will be on again at
/// the next start, until a change is saved.
#[cfg(unix)]
#[gpui::test]
fn turning_development_mode_off_without_saving_it_says_so(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    const NOT_SAVED: &str = "remote-error-detail:Development mode is off now, but this change couldn't be saved: it will be on again the next time the app starts.";
    let scratch = Scratch::new("page-dev-unsaved");
    let root = scratch.path();
    develop(root, "mine", &manifest("mine", ""), "");
    let (registry, _page, cx) = open(cx, root);
    let set = |on: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| registry.update(cx, |r, cx| r.set_dev_enabled(on, cx)));
        settle(cx);
    };
    let consent = || themes::read_key(&root.join("settings.json"), "extensionsDev");
    set(true, cx);
    wait(cx, "running", |cx| {
        state(&registry, "dev/mine", cx) == Some(PackageState::Running)
    });
    assert!(!drawn(cx, NOT_SAVED));

    let mode = |m| std::fs::set_permissions(root, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o555);
    if std::fs::write(root.join("probe"), "").is_ok() {
        mode(0o755);
        eprintln!("skipped: this user writes into read-only folders");
        return;
    }
    click(cx, "user-extensions-dev-toggle");
    mode(0o755);
    assert_eq!(consent().unwrap()["enabled"], json!(true), "it was saved");
    assert_eq!(state(&registry, "dev/mine", cx), None);
    wait(cx, "it stopped", |cx| {
        cx.update(|_, cx| registry.read(cx).live_threads()) == 0
    });
    assert!(drawn(cx, NOT_SAVED));

    set(true, cx);
    wait(cx, "drawn", |_| true);
    assert!(!drawn(cx, NOT_SAVED));
    set(false, cx);
    wait(cx, "it stopped again", |cx| {
        cx.update(|_, cx| registry.read(cx).live_threads()) == 0
    });
    assert!(!drawn(cx, NOT_SAVED));
    assert_eq!(consent().unwrap()["enabled"], json!(false));
}

/// The state, the switch, details and Remove stay inside a narrow or wide
/// window at 80, 100 and 150 % interface size, with the details open.
#[gpui::test]
fn a_package_row_fits_at_any_size(cx: &mut TestAppContext) {
    let scratch = Scratch::new("page-sizes");
    let root = scratch.path();
    let decls = r#", "description": "A package with a long description that has to wrap in a narrow window.",
        "settings": [
        { "id": "on", "type": "toggle", "title": "Remind me", "default": true },
        { "id": "every", "type": "choice", "title": "Every", "choices": [20, 30], "default": 20 },
        { "id": "greeting", "type": "text", "title": "Greeting", "maxLength": 40, "default": "Hi" },
        { "id": "volume", "type": "number", "title": "Volume", "min": 0, "max": 100, "default": 50 }
    ]"#;
    install(root, "wide", &manifest("wide", decls), "");
    develop(root, "mine", &manifest("mine", decls), "");
    let (registry, _page, cx) = open(cx, root);
    wait(cx, "found", |cx| state(&registry, "wide", cx).is_some());
    cx.update(|_, cx| registry.update(cx, |r, cx| r.set_dev_enabled(true, cx)));
    settle(cx);
    wait(cx, "running", |cx| {
        state(&registry, "dev/mine", cx) == Some(PackageState::Running)
    });
    click(cx, "user-extension-details-wide");
    click(cx, "user-extension-toggle-wide");
    for width in [360., 960.] {
        for rem in [12.8, 16., 24.] {
            cx.simulate_resize(size(px(width), px(2400.)));
            cx.update(|window, _| window.set_rem_size(px(rem)));
            wait(cx, "drawn", |_| true);
            for selector in [
                "user-extension-state-wide:Off",
                "user-extension-toggle-wide",
                "user-extension-details-wide",
                "user-extension-remove-wide",
                "user-extension-confirm-enable-wide",
                "user-extension-setting-wide-on",
                "user-extension-setting-wide-every:20",
                "user-extension-setting-wide-greeting",
                "user-extension-setting-wide-volume",
                "user-extensions-folder",
                "user-extensions-dev-toggle",
                "user-extensions-dev-folder",
                "user-extension-state-dev/mine:Running",
                "user-extension-dev-dev/mine",
                "user-extension-details-dev/mine",
            ] {
                let bounds = cx
                    .debug_bounds(selector)
                    .unwrap_or_else(|| panic!("{selector} at {width} px, {rem} px rem"));
                assert!(
                    bounds.left() >= px(0.) && bounds.right() <= px(width),
                    "{selector} out of a {width} px window at {rem} px rem: {bounds:?}"
                );
            }
        }
    }
}

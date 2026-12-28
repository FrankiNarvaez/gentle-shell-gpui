//! Configuration › Extensions, the app's own extensions
//! (docs/adr/0005-user-extensions.md): what the extensions folder holds,
//! each package's state, a switch that asks before it enables one, Remove,
//! and its details: commands, settings drawn from its manifest, why the app
//! disabled it, the problems that keep it from loading and its log. Below
//! them, development mode: its one consent and the development folder's
//! packages, which need no switch of their own.

use std::collections::{HashMap, HashSet};

use gentle_core::extensions::lifecycle::ACTIVE_MAX;
use gentle_core::extensions::{SettingDecl, SettingKind};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use super::layout::{Tone, actions, field, note, section_described, setting, stacked, switch};
use crate::features::extensions::registry::{PackageState, PackageView, Registry, SettingView};
use crate::features::extensions::saved::Reason;
use crate::shared::button::ActionButton;
use crate::shared::{language, ui};

/// The author guide.
const GUIDE: &str =
    "https://github.com/Gentleman-Programming/gentle-shell-gpui/blob/main/docs/extensions.md";

/// What the person is being asked about a package.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Confirm {
    Enable(String),
    Remove(String),
    /// Development mode.
    Dev,
}

/// A setting's place: its extension and its key.
type Slot = (String, String);

pub(super) struct UserExtensions {
    registry: Option<Entity<Registry>>,
    /// Packages whose details are open.
    open: HashSet<String>,
    confirm: Option<Confirm>,
    /// Why the last change of a setting was refused, in English.
    errors: HashMap<Slot, String>,
    /// Why removing a package was refused: its id and the reason.
    remove_error: Option<(String, String)>,
    /// The text and number settings' fields.
    fields: HashMap<Slot, (Entity<InputState>, Subscription)>,
    _registry: Option<Subscription>,
}

impl UserExtensions {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let registry = crate::features::extensions::registry(cx);
        let observing = registry
            .as_ref()
            .map(|registry| cx.observe(registry, |_, _, cx| cx.notify()));
        Self {
            registry,
            open: HashSet::new(),
            confirm: None,
            errors: HashMap::new(),
            remove_error: None,
            fields: HashMap::new(),
            _registry: observing,
        }
    }

    fn update_registry<R>(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Registry, &mut Context<Registry>) -> R,
    ) -> Option<R> {
        let registry = self.registry.clone()?;
        Some(registry.update(cx, f))
    }

    /// The switch asked for `on`: off at once; on only once confirmed.
    fn toggle(&mut self, id: &str, on: bool, cx: &mut Context<Self>) {
        if on {
            self.confirm = Some(Confirm::Enable(id.to_string()));
        } else {
            self.confirm = None;
            self.update_registry(cx, |r, cx| r.disable(id, cx));
        }
        cx.notify();
    }

    /// Development mode's switch: off at once; on only once confirmed.
    fn toggle_dev(&mut self, on: bool, cx: &mut Context<Self>) {
        self.confirm = on.then_some(Confirm::Dev);
        if !on {
            self.update_registry(cx, |r, cx| r.set_dev_enabled(false, cx));
        }
        cx.notify();
    }

    /// The person answered the open question.
    fn answer(&mut self, yes: bool, cx: &mut Context<Self>) {
        match self.confirm.take() {
            Some(Confirm::Enable(id)) if yes => {
                self.update_registry(cx, |r, cx| r.enable(&id, cx));
            }
            Some(Confirm::Dev) if yes => {
                self.update_registry(cx, |r, cx| r.set_dev_enabled(true, cx));
            }
            Some(Confirm::Remove(id)) if yes => {
                let removed = self.update_registry(cx, |r, cx| r.remove(&id, cx));
                if let Some(Err(error)) = removed {
                    self.remove_error = Some((id, error));
                } else {
                    // A package installed again later starts from its
                    // stored values, not from what these fields held.
                    self.fields.retain(|(ext, _), _| *ext != id);
                    self.errors.retain(|(ext, _), _| *ext != id);
                    self.open.remove(&id);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Sets extension `ext`'s setting `key`; a refusal shows under it.
    fn set(&mut self, ext: &str, key: &str, value: Value, cx: &mut Context<Self>) {
        let result = self.update_registry(cx, |r, cx| r.set_setting(ext, key, value, cx));
        let slot = (ext.to_string(), key.to_string());
        match result {
            Some(Err(error)) => {
                self.errors.insert(slot, error);
            }
            _ => {
                self.errors.remove(&slot);
            }
        }
        cx.notify();
    }

    /// A text or number field was left or Enter was pressed: its text is
    /// set when it differs from the value in use.
    fn commit(&mut self, ext: &str, decl: &SettingDecl, typed: &str, cx: &mut Context<Self>) {
        let value = match decl.kind {
            SettingKind::Number { .. } => number(typed),
            _ => Value::String(typed.to_string()),
        };
        let current = self.registry.as_ref().and_then(|registry| {
            registry
                .read(cx)
                .list(cx)
                .into_iter()
                .find(|p| p.id == ext)?
                .settings
                .into_iter()
                .find(|s| s.decl.id == decl.id)
                .map(|s| s.value)
        });
        let unchanged = current.is_some_and(|current| same(&current, &value));
        if unchanged
            && !self
                .errors
                .contains_key(&(ext.to_string(), decl.id.clone()))
        {
            return;
        }
        self.set(ext, &decl.id, value, cx);
    }

    /// The field of text or number setting `decl`, made the first time it
    /// shows, holding the value in use.
    fn field(
        &mut self,
        ext: &str,
        decl: &SettingDecl,
        value: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let slot = (ext.to_string(), decl.id.clone());
        if let Some((state, _)) = self.fields.get(&slot) {
            return state.clone();
        }
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        let kind = decl.kind.clone();
        let state = cx.new(|cx| {
            let state = InputState::new(window, cx);
            let mut state = match kind {
                SettingKind::Text { max_length } => {
                    state.validate(move |text, _| text.chars().count() <= max_length)
                }
                SettingKind::Number { min, max, .. } => state
                    .validate(|text, _| {
                        text.chars()
                            .all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
                    })
                    .placeholder(range(min, max)),
                _ => state,
            };
            state.set_value(text, window, cx);
            state
        });
        let (owner, decl) = (ext.to_string(), decl.clone());
        let subscription = cx.subscribe_in(
            &state,
            window,
            move |this, input, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let typed = input.read(cx).value().to_string();
                    this.commit(&owner, &decl, &typed, cx);
                }
            },
        );
        self.fields.insert(slot, (state.clone(), subscription));
        state
    }
}

/// Typed text as a JSON number (whole numbers without a fraction); text
/// that isn't one stays text, which the declaration then refuses.
fn number(typed: &str) -> Value {
    let typed = typed.trim();
    match typed.parse::<f64>() {
        Ok(n) if n.is_finite() && n.fract() == 0. && n.abs() < 9e15 => Value::from(n as i64),
        Ok(n) => serde_json::Number::from_f64(n).map_or_else(|| typed.into(), Value::Number),
        Err(_) => Value::String(typed.to_string()),
    }
}

/// Two values the same, `20` and `20.0` included.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => a == b,
    }
}

/// A number setting's range as its field's prompt: "0–100", "≥ 0", "≤ 100".
fn range(min: Option<serde_json::Number>, max: Option<serde_json::Number>) -> String {
    match (min, max) {
        (Some(min), Some(max)) => format!("{min}–{max}"),
        (Some(min), None) => format!("≥ {min}"),
        (None, Some(max)) => format!("≤ {max}"),
        (None, None) => String::new(),
    }
}

/// A choice as shown when it has no label.
fn choice_text(choice: &Value) -> String {
    match choice {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// Why the app disabled an extension, in a few words.
fn reason_text(reason: Reason, cx: &App) -> String {
    language::text(
        cx,
        match reason {
            Reason::Overrun => "settings.user_extensions.reason.overrun",
            Reason::LoadError => "settings.user_extensions.reason.load_error",
            Reason::OutOfMemory => "settings.user_extensions.reason.out_of_memory",
            Reason::Panic => "settings.user_extensions.reason.panic",
        },
    )
}

/// A package's state chip: its text and color.
fn state_chip(state: &PackageState, cx: &App) -> (String, Hsla) {
    let text = |key: &'static str| language::text(cx, key);
    match state {
        PackageState::Running => (
            text("settings.user_extensions.state.running"),
            ui::success(),
        ),
        PackageState::Off => (text("settings.user_extensions.state.off"), ui::muted()),
        PackageState::Disabled(disabled) => (
            text("settings.user_extensions.state.disabled")
                .replace("{reason}", &reason_text(disabled.reason, cx)),
            ui::warning(),
        ),
        PackageState::Changed => (
            text("settings.user_extensions.state.changed"),
            ui::warning(),
        ),
        PackageState::Rejected(_) => (
            text("settings.user_extensions.state.rejected"),
            ui::danger(),
        ),
        PackageState::NotStopped => (
            text("settings.user_extensions.state.not_stopped"),
            ui::danger(),
        ),
        PackageState::OverLimit => (
            text("settings.user_extensions.state.over_limit")
                .replace("{max}", &ACTIVE_MAX.to_string()),
            ui::warning(),
        ),
    }
}

impl Render for UserExtensions {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (packages, folder) = match &self.registry {
            Some(registry) => {
                let registry = registry.read(cx);
                (registry.list(cx), Some(registry.extensions_dir()))
            }
            None => (Vec::new(), None),
        };
        let mut page =
            v_flex()
                .gap_3()
                .child(self.header(packages.iter().all(|p| p.dev), folder, cx));
        for package in packages.iter().filter(|p| !p.dev) {
            page = page.child(self.package(package, window, cx));
        }
        if let Some(registry) = self.registry.clone() {
            page = page.child(self.development(registry.read(cx), cx));
        }
        for package in packages.iter().filter(|p| p.dev) {
            page = page.child(self.package(package, window, cx));
        }
        page
    }
}

impl UserExtensions {
    /// What extensions are and may do, the folder, the guide, Reload; and
    /// the empty state's line.
    fn header(
        &self,
        empty: bool,
        folder: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) -> Div {
        let reload = self.registry.is_some();
        section_described(
            IconName::Puzzle,
            language::text(cx, "settings.user_extensions.section"),
            language::text(cx, "settings.user_extensions.intro"),
        )
        .when(empty, |section| {
            section.child(
                div()
                    .debug_selector(|| "user-extensions-empty".into())
                    .pb_3()
                    .text_sm()
                    .text_color(ui::muted())
                    .child(language::text(cx, "settings.user_extensions.empty")),
            )
        })
        .child(
            actions()
                .child(
                    ActionButton::new("user-extensions-guide")
                        .ghost()
                        .small()
                        .icon(Icon::new(IconName::ExternalLink))
                        .label(language::text(cx, "settings.user_extensions.guide"))
                        .on_click(|_, _, cx| cx.open_url(GUIDE)),
                )
                .when_some(folder, |row, folder| {
                    row.child(
                        ActionButton::new("user-extensions-folder")
                            .debug_selector(|| "user-extensions-folder".into())
                            .secondary()
                            .small()
                            .icon(Icon::new(IconName::FolderOpen))
                            .label(language::text(cx, "settings.user_extensions.open_folder"))
                            .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                    )
                })
                .when(reload, |row| {
                    row.child(
                        ActionButton::new("user-extensions-reload")
                            .secondary()
                            .small()
                            .icon(Icon::new(IconName::RefreshCw))
                            .label(language::text(cx, "settings.user_extensions.reload"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.update_registry(cx, |r, cx| r.reload(cx));
                            })),
                    )
                }),
        )
    }

    /// Development mode: its switch, that turning it off wasn't saved, the
    /// question it asks, and while it is on its folder.
    fn development(&self, registry: &Registry, cx: &Context<Self>) -> Div {
        let text = |key: &'static str| language::text(cx, key);
        let (on, folder) = (registry.dev_enabled(), registry.dev_dir());
        section_described(
            IconName::Code,
            text("settings.user_extensions.dev.section"),
            text("settings.user_extensions.dev.intro"),
        )
        .child(setting(
            text("settings.user_extensions.dev.enable"),
            Some(text("settings.user_extensions.dev.enable_why").into()),
            div()
                .debug_selector(|| "user-extensions-dev-toggle".into())
                .child(switch(
                    "user-extensions-dev-switch",
                    on,
                    cx.listener(|this, on: &bool, _, cx| this.toggle_dev(*on, cx)),
                )),
        ))
        .when(registry.dev_withdrawal_unsaved(), |section| {
            section.child(note(
                Tone::Danger,
                text("settings.user_extensions.dev.not_saved"),
            ))
        })
        .when(self.confirm == Some(Confirm::Dev), |section| {
            section.child(self.ask(
                "dev",
                text("settings.user_extensions.dev.ask"),
                None,
                text("settings.user_extensions.dev.ask_body"),
                (text("settings.user_extensions.dev.confirm"), true),
                cx,
            ))
        })
        .when(on, |section| {
            section.child(
                actions().child(
                    ActionButton::new("user-extensions-dev-folder")
                        .debug_selector(|| "user-extensions-dev-folder".into())
                        .secondary()
                        .small()
                        .icon(Icon::new(IconName::FolderOpen))
                        .label(text("settings.user_extensions.dev.open_folder"))
                        .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                ),
            )
        })
    }

    /// One package: its name, version, state and description; the switch,
    /// details and Remove (one in development has only its details, and its
    /// mark); the question asked about it; its details.
    fn package(&mut self, p: &PackageView, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let id = p.id.clone();
        let open = self.open.contains(&id);
        let (state, color) = state_chip(&p.state, cx);
        let running = p.state == PackageState::Running;
        let rejected = matches!(p.state, PackageState::Rejected(_));
        let state_selector = format!("user-extension-state-{id}:{state}");
        let toggle_selector = format!("user-extension-toggle-{id}");
        let target = id.clone();
        let mut card = ui::card()
            .debug_selector({
                let id = id.clone();
                move || format!("user-extension-{id}")
            })
            .w_full()
            .min_w_0()
            .p_4()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_x_2()
                                    .gap_y_1()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(ui::fg())
                                            .child(p.name.clone()),
                                    )
                                    .children(p.version.clone().map(|version| {
                                        div().text_xs().text_color(ui::faint()).child(version)
                                    }))
                                    .when(p.dev, |line| {
                                        let selector = format!("user-extension-dev-{id}");
                                        line.child(
                                            ui::chip(
                                                language::text(
                                                    cx,
                                                    "settings.user_extensions.dev.chip",
                                                ),
                                                ui::info(),
                                            )
                                            .debug_selector(move || selector),
                                        )
                                    })
                                    .child(
                                        ui::chip(state, color)
                                            .debug_selector(move || state_selector),
                                    ),
                            )
                            .children(p.description.clone().map(|description| {
                                div().text_xs().text_color(ui::muted()).child(description)
                            })),
                    )
                    .child(
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .items_center()
                            .when(!p.dev, |controls| {
                                controls.child(
                                    div().debug_selector(move || toggle_selector).child(
                                        switch(
                                            SharedString::from(format!(
                                                "user-extension-switch-{id}"
                                            )),
                                            running,
                                            cx.listener(move |this, on: &bool, _, cx| {
                                                this.toggle(&target, *on, cx)
                                            }),
                                        )
                                        .disabled(rejected),
                                    ),
                                )
                            })
                            .child(
                                ActionButton::new(SharedString::from(format!(
                                    "user-extension-details-{id}"
                                )))
                                .debug_selector({
                                    let id = id.clone();
                                    move || format!("user-extension-details-{id}")
                                })
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(if open {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                }))
                                .tooltip(language::text(cx, "settings.user_extensions.details"))
                                .on_click(cx.listener({
                                    let id = id.clone();
                                    move |this, _, _, cx| {
                                        if !this.open.remove(&id) {
                                            this.open.insert(id.clone());
                                        }
                                        cx.notify();
                                    }
                                })),
                            )
                            .when(!p.dev, |controls| {
                                controls.child(
                                    ActionButton::new(SharedString::from(format!(
                                        "user-extension-remove-{id}"
                                    )))
                                    .debug_selector({
                                        let id = id.clone();
                                        move || format!("user-extension-remove-{id}")
                                    })
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Trash))
                                    .tooltip(language::text(cx, "settings.user_extensions.remove"))
                                    .on_click(cx.listener({
                                        let id = id.clone();
                                        move |this, _, _, cx| {
                                            this.confirm = Some(Confirm::Remove(id.clone()));
                                            this.remove_error = None;
                                            cx.notify();
                                        }
                                    })),
                                )
                            }),
                    ),
            );
        if let Some(question) = self.question(p, cx) {
            card = card.child(question);
        }
        if p.refused {
            card = card.child(note(
                Tone::Warning,
                language::text(cx, "settings.user_extensions.limit_refused")
                    .replace("{max}", &ACTIVE_MAX.to_string()),
            ));
        }
        if let Some((_, error)) = self.remove_error.as_ref().filter(|(at, _)| *at == id) {
            card = card.child(note(
                Tone::Danger,
                language::text(cx, "settings.user_extensions.remove_error")
                    .replace("{error}", error),
            ));
        }
        if open {
            card = card.child(self.details(p, window, cx));
        }
        card
    }

    /// The question open about package `p`, if any: enabling it says what
    /// it can do (and, when it changed, why it asks again); removing it says
    /// what goes.
    fn question(&self, p: &PackageView, cx: &mut Context<Self>) -> Option<Div> {
        let text = |key: &'static str| language::text(cx, key);
        let (enable, title, body, yes) = match &self.confirm {
            Some(Confirm::Enable(id)) if *id == p.id => (
                true,
                text("settings.user_extensions.enable.title").replace("{name}", &p.name),
                text("settings.user_extensions.enable.body"),
                text("settings.user_extensions.enable.confirm"),
            ),
            Some(Confirm::Remove(id)) if *id == p.id => (
                false,
                text("settings.user_extensions.remove.title").replace("{name}", &p.name),
                text("settings.user_extensions.remove.body"),
                text("settings.user_extensions.remove"),
            ),
            _ => return None,
        };
        let changed = (enable && p.state == PackageState::Changed)
            .then(|| text("settings.user_extensions.enable.changed"));
        Some(self.ask(&p.id, title, changed, body, (yes, enable), cx))
    }

    /// A question about `id`: its `title`, `changed` (why it asks again) and
    /// what a yes does; its buttons, `yes` (whether it enables something, or
    /// else removes it) and Cancel.
    fn ask(
        &self,
        id: &str,
        title: String,
        changed: Option<String>,
        body: String,
        (yes, enable): (String, bool),
        cx: &Context<Self>,
    ) -> Div {
        let tint = if enable { ui::warning() } else { ui::danger() };
        let id = id.to_string();
        let title_selector = format!("user-extension-question-{id}:{title}");
        let changed_selector = format!("user-extension-changed-{id}");
        let yes_selector = if enable {
            format!("user-extension-confirm-enable-{id}")
        } else {
            format!("user-extension-confirm-remove-{id}")
        };
        v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(tint.opacity(0.08))
            .child(
                div()
                    .debug_selector(move || title_selector)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(ui::fg())
                    .child(title),
            )
            .when_some(changed, |d, changed| {
                d.child(
                    div()
                        .debug_selector(move || changed_selector)
                        .text_xs()
                        .text_color(ui::muted())
                        .child(changed),
                )
            })
            .child(div().text_xs().text_color(ui::muted()).child(body))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child({
                        let button = ActionButton::new(SharedString::from(yes_selector.clone()))
                            .debug_selector(move || yes_selector)
                            .small()
                            .label(yes)
                            .on_click(cx.listener(|this, _, _, cx| this.answer(true, cx)));
                        if enable {
                            button.primary().icon(Icon::new(IconName::Check))
                        } else {
                            button.danger().icon(Icon::new(IconName::Trash))
                        }
                    })
                    .child(
                        ActionButton::new(SharedString::from(format!(
                            "user-extension-cancel-{id}"
                        )))
                        .debug_selector(move || format!("user-extension-cancel-{id}"))
                        .secondary()
                        .small()
                        .label(language::text(cx, "settings.user_extensions.cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.answer(false, cx))),
                    ),
            )
    }

    /// Package `p`'s details: why it was disabled or can't load, its
    /// commands, its settings and its log.
    fn details(&mut self, p: &PackageView, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let id = p.id.clone();
        let mut details = v_flex().w_full().min_w_0().pt_1();
        if let PackageState::Disabled(disabled) = &p.state {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            let when =
                gentle_core::sessions::relative_time(now_ms, disabled.at as i64 * 1000, &|key| {
                    language::text(cx, key)
                });
            let headline = language::text(cx, "settings.user_extensions.disabled_at")
                .replace("{when}", &when)
                .replace("{reason}", &reason_text(disabled.reason, cx));
            let selector = format!("user-extension-reason-{id}");
            details = details.child(stacked(
                headline,
                None,
                diagnostic(&disabled.detail).debug_selector(move || selector),
            ));
        }
        if let PackageState::Rejected(problems) = &p.state {
            details = details.child(stacked(
                language::text(cx, "settings.user_extensions.rejected"),
                None,
                ui::well_box()
                    .p_2()
                    .gap_1()
                    .children(problems.iter().map(|problem| {
                        let selector = format!("user-extension-problem-{id}:{problem}");
                        div()
                            .debug_selector(move || selector)
                            .text_color(ui::fg())
                            .child(problem.clone())
                    })),
            ));
        }
        if !p.commands.is_empty() {
            details = details.child(stacked(
                language::text(cx, "settings.user_extensions.commands"),
                None,
                v_flex().gap_1().children(p.commands.iter().map(|command| {
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .text_color(ui::fg())
                        .child(
                            Icon::new(IconName::Command)
                                .xsmall()
                                .text_color(ui::faint()),
                        )
                        .child(command.title.clone())
                })),
            ));
        }
        for setting in &p.settings {
            let control = self.setting(&id, setting, window, cx);
            details = details.child(control);
        }
        if !p.logs.is_empty() {
            details = details.child(stacked(
                language::text(cx, "settings.user_extensions.log"),
                None,
                ui::well_box()
                    .id(SharedString::from(format!("user-extension-log-{id}")))
                    .debug_selector({
                        let id = id.clone();
                        move || format!("user-extension-log-{id}")
                    })
                    .max_h(rems(160. / 16.))
                    .overflow_y_scroll()
                    .p_2()
                    .children(
                        p.logs
                            .iter()
                            .map(|line| div().text_color(ui::fg()).child(line.clone())),
                    ),
            ));
        }
        details
    }

    /// One declared setting as its control: a switch, a menu of the
    /// choices, a text field (up to its `maxLength`) or a number field
    /// (prompting its range); a refused change shows under it.
    fn setting(
        &mut self,
        ext: &str,
        s: &SettingView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let lang = language::code(cx);
        let decl = &s.decl;
        let title = decl.title.get(&lang).to_string();
        let hint = decl
            .description
            .as_ref()
            .map(|d| SharedString::from(d.get(&lang).to_string()));
        let key = decl.id.clone();
        let control_id = format!("user-extension-setting-{ext}-{key}");
        let error = self.errors.get(&(ext.to_string(), key.clone())).cloned();
        let control: Div = match &decl.kind {
            SettingKind::Toggle => {
                let (owner, key) = (ext.to_string(), key.clone());
                setting(
                    title,
                    hint,
                    div()
                        .debug_selector({
                            let selector = control_id.clone();
                            move || selector
                        })
                        .child(switch(
                            SharedString::from(control_id),
                            s.value.as_bool().unwrap_or(false),
                            cx.listener(move |this, on: &bool, _, cx| {
                                this.set(&owner, &key, Value::Bool(*on), cx)
                            }),
                        )),
                )
            }
            SettingKind::Choice { choices, labels } => {
                let names: Vec<String> = choices
                    .iter()
                    .enumerate()
                    .map(|(i, choice)| {
                        labels
                            .as_ref()
                            .and_then(|labels| labels.get(i))
                            .map_or_else(|| choice_text(choice), |l| l.get(&lang).to_string())
                    })
                    .collect();
                let current = choices.iter().position(|c| same(c, &s.value));
                let shown = current.map_or_else(|| choice_text(&s.value), |i| names[i].clone());
                let view = cx.entity().downgrade();
                let (owner, choices) = (ext.to_string(), choices.clone());
                let selector = format!("{control_id}:{shown}");
                setting(
                    title,
                    hint,
                    ActionButton::new(SharedString::from(control_id))
                        .debug_selector(move || selector)
                        .secondary()
                        .small()
                        .dropdown_caret(true)
                        .label(shown)
                        .dropdown_menu(move |menu, _, _| {
                            names.iter().enumerate().fold(menu, |menu, (i, name)| {
                                let (view, owner, key) = (view.clone(), owner.clone(), key.clone());
                                let choice = choices[i].clone();
                                menu.item(
                                    PopupMenuItem::new(name.clone())
                                        .checked(current == Some(i))
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.set(&owner, &key, choice.clone(), cx)
                                            });
                                        }),
                                )
                            })
                        }),
                )
            }
            SettingKind::Text { .. } => {
                let state = self.field(ext, decl, &s.value, window, cx);
                stacked(
                    title,
                    hint,
                    field(
                        Input::new(&state).appearance(false).small(),
                        error.is_some(),
                    )
                    .debug_selector(move || control_id),
                )
            }
            SettingKind::Number { .. } => {
                let state = self.field(ext, decl, &s.value, window, cx);
                setting(
                    title,
                    hint,
                    field(
                        Input::new(&state).appearance(false).small(),
                        error.is_some(),
                    )
                    .w(rems(128. / 16.))
                    .debug_selector(move || control_id),
                )
            }
        };
        v_flex()
            .w_full()
            .gap_1()
            .child(control)
            .when_some(error, |d, error| {
                d.child(note(
                    Tone::Danger,
                    language::text(cx, "settings.user_extensions.setting_error")
                        .replace("{error}", &error),
                ))
            })
    }
}

/// An author diagnostic, in English as written, in the code font.
fn diagnostic(text: &str) -> Div {
    ui::well_box()
        .p_2()
        .text_color(ui::fg())
        .child(text.to_string())
}

#[cfg(test)]
mod tests;

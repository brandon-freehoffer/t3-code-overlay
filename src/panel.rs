//! The panel the hotkey opens: agent list, one thread, and settings.
use crate::theme;
use eframe::egui::{self, Button, Key, Modifiers, RichText, ScrollArea, TextEdit, vec2};
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use global_hotkey::hotkey::HotKey;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    time::{Duration, Instant},
};
use t3_overlay::{
    client::{Client, Cmd, Link, Send, State},
    limits::Account,
    model::{Agent, Decision, Entry, Phase, Question, Request},
    settings::{Colors, Corner, Settings, Theme},
};

/// How long a newly shown request ignores clicks, so one meant for whatever was there before
/// can't approve it.
const ARM_DELAY: Duration = Duration::from_millis(500);

#[derive(Default, Clone)]
struct Draft {
    picked: BTreeSet<usize>,
    custom: String,
}

#[derive(Default)]
pub struct Panel {
    pub settings_open: bool,
    link: String,
    replies: HashMap<String, String>,
    answers: HashMap<(String, String), Draft>,
    shown_at: HashMap<String, Instant>,
    confirm_stop: Option<(String, Instant)>,
    pub recording: bool,
    combo: Combo,
    /// The window is being dragged by its top row.
    moving: bool,
    pub hotkey_error: Option<String>,
    markdown: CommonMarkCache,
}

/// What the panel asks the app to do.
#[derive(Default)]
pub struct Actions {
    pub close: bool,
    pub quit: bool,
    pub settings_changed: bool,
    pub hotkey: Option<String>,
    /// The hotkey is released while a new one is recorded.
    pub recording: bool,
}

fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).color(theme::colors().muted)
}

fn primary(text: &str) -> Button<'_> {
    Button::new(RichText::new(text).color(theme::colors().on_attention).strong()).fill(theme::colors().attention)
}

/// The window has no frame, so its own edges and corners resize it.
fn resize_edges(ui: &egui::Ui) {
    use egui::{CursorIcon as Cursor, ResizeDirection as Dir};
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 16.0;
    let all = ui.ctx().viewport_rect();
    let (l, t, r, b) = (all.left(), all.top(), all.right(), all.bottom());
    // Corners come last because they overlap the edges. `DRAG`, unlike `drag()`, keeps them out of Tab order.
    for (name, dir, cursor, from, to) in [
        ("n", Dir::North, Cursor::ResizeVertical, (l, t), (r, t + EDGE)),
        ("s", Dir::South, Cursor::ResizeVertical, (l, b - EDGE), (r, b)),
        ("w", Dir::West, Cursor::ResizeHorizontal, (l, t), (l + EDGE, b)),
        ("e", Dir::East, Cursor::ResizeHorizontal, (r - EDGE, t), (r, b)),
        ("nw", Dir::NorthWest, Cursor::ResizeNwSe, (l, t), (l + CORNER, t + CORNER)),
        ("ne", Dir::NorthEast, Cursor::ResizeNeSw, (r - CORNER, t), (r, t + CORNER)),
        ("sw", Dir::SouthWest, Cursor::ResizeNeSw, (l, b - CORNER), (l + CORNER, b)),
        ("se", Dir::SouthEast, Cursor::ResizeNwSe, (r - CORNER, b - CORNER), (r, b)),
    ] {
        let area = egui::Rect::from_min_max(from.into(), to.into());
        let grip = ui.interact(area, ui.scope_id().with(("resize", name)), egui::Sense::DRAG).on_hover_and_drag_cursor(cursor);
        if grip.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
        }
    }
}

fn ago(ms: i64) -> String {
    let secs = (jiff::Timestamp::now().as_millisecond() - ms).max(0) / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86400 => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
        _ => format!("{}d", secs / 86400),
    }
}

fn is_modifier(key: Key) -> bool {
    use Key::*;
    matches!(key, ShiftLeft | ShiftRight | ControlLeft | ControlRight | AltLeft | AltRight | SuperLeft | SuperRight)
}

/// The key to store for a press. Shift turns 1 into "!", but the shortcut is still for the 1 key.
fn unshifted(key: Key, physical: Option<Key>) -> Key {
    use Key::*;
    let digit = |k: Key| matches!(k, Num0 | Num1 | Num2 | Num3 | Num4 | Num5 | Num6 | Num7 | Num8 | Num9);
    let shifted = matches!(key, Exclamationmark | Questionmark | Colon | Pipe | Plus | OpenCurlyBracket | CloseCurlyBracket);
    // Which symbols sit on the number keys depends on the keyboard layout.
    let symbol = matches!(key, Comma | Minus | Period | Equals | Semicolon | Slash | Quote | Backtick);
    match physical {
        Some(physical) if shifted || symbol && digit(physical) => physical,
        _ => key,
    }
}

const CLIPBOARD: &str = "That would stop copy, cut or paste from working in other programs. Try another shortcut.";

/// Ctrl+C and the like. A hotkey takes its keys from every program.
fn is_clipboard(key: Key, m: Modifiers) -> bool {
    m.ctrl && !m.alt && (key == Key::Insert || !m.shift && matches!(key, Key::C | Key::X | Key::V))
}

/// The shortcut being recorded. It counts once a key is let go, because keys pressed together
/// arrive one by one and in any order.
#[derive(Default)]
struct Combo {
    modifiers: Modifiers,
    key: Option<Key>,
    /// A second ordinary key was pressed too.
    crowded: bool,
}

impl Combo {
    /// Takes in one frame of input. Returns the finished shortcut, or why it can't be one.
    fn read(&mut self, events: &[egui::Event], now: Modifiers) -> Option<Result<String, &'static str>> {
        for event in events {
            let (key, pressed, modifiers) = match event {
                egui::Event::Key { repeat: true, .. } => continue,
                egui::Event::Key { key, physical_key, pressed, modifiers, .. } => {
                    (unshifted(*key, *physical_key), *pressed, *modifiers)
                }
                // Clipboard shortcuts arrive as these instead of as keys.
                egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) | egui::Event::PasteImage(_) => {
                    *self = Self::default();
                    return Some(Err(CLIPBOARD));
                }
                _ => continue,
            };
            if pressed {
                self.modifiers |= modifiers;
                if !is_modifier(key) && key != Key::Escape {
                    self.crowded |= self.key.is_some_and(|k| k != key);
                    self.key = Some(key);
                }
            } else if let Some(key) = self.key {
                let Combo { modifiers, crowded, .. } = std::mem::take(self);
                return Some(if crowded {
                    Err("A shortcut can have only one key besides Ctrl, Alt and Shift.")
                } else if is_clipboard(key, modifiers) {
                    Err(CLIPBOARD)
                } else {
                    hotkey_from(key, modifiers).ok_or("Use Ctrl or Alt with another key, or a function key.")
                });
            } else if matches!(key, Key::V | Key::Insert) {
                // Pasting an empty clipboard sends no press at all, only the key being let go.
                return Some(Err(CLIPBOARD));
            } else {
                self.modifiers = now;
            }
        }
        self.modifiers |= now;
        None
    }

    /// What is held so far, to show while recording.
    fn held(&self) -> Option<String> {
        let m = self.modifiers;
        let mut parts: Vec<&str> =
            [(m.ctrl, "Ctrl"), (m.alt, "Alt"), (m.shift, "Shift")].iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        parts.extend(self.key.map(|k| k.name()));
        (!parts.is_empty()).then(|| parts.join("+"))
    }
}

/// The hotkey as T3 Overlay stores and shows it, or None for a combination that would get in the way.
fn hotkey_from(key: Key, m: Modifiers) -> Option<String> {
    let function = matches!(key.name().strip_prefix('F'), Some(n) if n.parse::<u8>().is_ok());
    // Plain keys would be taken from the game.
    if is_modifier(key) || !(m.ctrl || m.alt) && !function {
        return None;
    }
    let mut out = String::new();
    for (on, name) in [(m.ctrl, "Ctrl+"), (m.alt, "Alt+"), (m.shift, "Shift+")] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(match key {
        Key::Backtick => "Backquote",
        Key::OpenBracket => "BracketLeft",
        Key::CloseBracket => "BracketRight",
        Key::Equals => "Equal",
        other => other.name(),
    });
    out.parse::<HotKey>().ok().map(|_| out)
}

fn answer(question: &Question, draft: &Draft) -> Option<Value> {
    let custom = draft.custom.trim();
    if question.custom && !custom.is_empty() {
        return Some(if question.multi { json!([custom]) } else { json!(custom) });
    }
    let picked: Vec<&str> =
        draft.picked.iter().filter_map(|i| question.choices.get(*i)).map(|c| c.value.as_str()).collect();
    match (question.multi, picked.as_slice()) {
        (_, []) => None,
        (true, all) if all.len() >= question.min_selections => Some(json!(all)),
        (true, _) => None,
        (false, [one, ..]) => Some(json!(one)),
    }
}

impl Panel {
    pub fn ui(&mut self, ui: &mut egui::Ui, client: &Client, settings: &mut Settings) -> Actions {
        let mut actions = Actions { recording: self.recording, ..Actions::default() };
        // Copying what a frame needs keeps the lock short; the state is a few kilobytes.
        let s = client.state();
        let view = State {
            link: s.link.clone(),
            pair_error: s.pair_error.clone(),
            loaded: s.loaded,
            agents: s.agents.clone(),
            open: s.open.clone(),
            detail: s.detail.clone(),
            detail_error: s.detail_error.clone(),
            replies: s.replies.clone(),
            answering: s.answering.clone(),
            stopping: s.stopping.clone(),
            notice: s.notice.clone(),
            limits: s.limits.clone(),
        };
        drop(s);

        egui::Frame::new()
            .fill(theme::colors().bg)
            .stroke(egui::Stroke::new(1.0, theme::colors().line))
            .corner_radius(8)
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                self.header(ui, client, &view, &mut actions);
                ui.add_space(4.0);
                if let Some(notice) = &view.notice {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(notice).color(theme::colors().failed));
                        if ui.small_button("Dismiss").clicked() {
                            client.state().notice = None;
                        }
                    });
                }
                if self.settings_open {
                    ScrollArea::vertical().id_salt("settings").auto_shrink(false).show(ui, |ui| {
                        self.settings(ui, client, &view, settings, &mut actions);
                    });
                } else if matches!(view.link, Link::Unpaired | Link::Pairing) {
                    self.pairing(ui, client, &view);
                } else if view.open.is_some() {
                    self.thread(ui, client, &view);
                } else {
                    self.list(ui, client, &view);
                }
            });

        // After everything else, so the edges win over what lies beneath them.
        resize_edges(ui);

        // Ctrl with + or - would zoom the panel instead of only being recorded.
        ui.ctx().options_mut(|o| o.zoom_with_keyboard = !actions.recording);
        let escape = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        if escape && self.recording {
            self.recording = false;
        } else if escape {
            actions.close = true;
        }
        // Agent text can hold any link; open web pages only.
        ui.ctx().output_mut(|o| {
            o.commands.retain(|c| match c {
                egui::OutputCommand::OpenUrl(open) => {
                    open.url.starts_with("https://") || open.url.starts_with("http://")
                }
                _ => true,
            })
        });
        actions
    }

    fn header(&mut self, ui: &mut egui::Ui, client: &Client, view: &State, actions: &mut Actions) {
        // The window has no title bar, so its top row moves it. Added first, so buttons sit on top.
        let bar = egui::Rect::from_min_size(ui.cursor().min, vec2(ui.available_width(), 30.0));
        // A press on a button also starts a drag of the row behind it, so wait until the pointer moves:
        // handing the window over sooner would swallow the click.
        let held = ui.interact(bar, ui.scope_id().with("drag"), egui::Sense::drag()).dragged();
        let moving = held && ui.input(|i| i.pointer.is_decidedly_dragging());
        if moving && !self.moving {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        self.moving = moving;
        ui.horizontal(|ui| {
            let agent = view.open.as_ref().and_then(|id| view.agents.iter().find(|a| &a.id == id));
            if self.settings_open || view.open.is_some() {
                if ui.button("Back").clicked() {
                    if self.settings_open {
                        self.settings_open = false;
                        self.recording = false;
                    } else {
                        client.send(Cmd::Open(None));
                    }
                }
            }
            let title = if self.settings_open {
                "Settings"
            } else if matches!(view.link, Link::Unpaired | Link::Pairing) {
                "Connect to T3 Code"
            } else if let Some(agent) = agent {
                &agent.title
            } else if view.open.is_some() {
                "Thread"
            } else {
                "Agents"
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Close").on_hover_text("Esc").clicked() {
                    actions.close = true;
                }
                if !self.settings_open && ui.button("Settings").clicked() {
                    self.settings_open = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(title).heading().strong()).truncate().selectable(false));
                });
            });
        });
    }

    fn pairing(&mut self, ui: &mut egui::Ui, client: &Client, view: &State) {
        ui.label("Connect the overlay to the T3 Code that runs your agents.");
        ui.add_space(6.0);
        ui.label("In T3 Code, open Settings, then Sharing & access, and create a pairing link. If you run T3 Code from a terminal, use:");
        ui.code("t3 pair");
        ui.add_space(6.0);
        ui.label(muted("Pairing link"));
        let edit = ui.horizontal(|ui| {
            // The button takes its width first; the box fills the rest.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let paste = ui.button("Paste").clicked();
                let edit = ui.add(
                    TextEdit::singleline(&mut self.link)
                        .hint_text("http://127.0.0.1:3773/pair#token=…")
                        .desired_width(f32::INFINITY),
                );
                // eframe's own paste request does nothing in a second window, so read the clipboard here.
                if paste && let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                    self.link = text;
                }
                edit
            })
            .inner
        })
        .inner;
        let busy = view.link == Link::Pairing;
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        ui.add_space(4.0);
        let label = if busy { "Connecting…" } else { "Connect" };
        let ready = !busy && !self.link.trim().is_empty();
        if (ui.add_enabled(ready, primary(label)).clicked() || enter) && ready {
            client.send(Cmd::Pair(std::mem::take(&mut self.link)));
        }
        if let Some(why) = &view.pair_error {
            ui.label(RichText::new(why).color(theme::colors().failed));
        }
        ui.add_space(6.0);
        ui.label(muted("The overlay can read your threads and plan limits, reply, answer requests and stop agents. It can't open terminals, read files or change T3 Code's settings."));
    }

    fn connection_line(ui: &mut egui::Ui, view: &State) {
        match &view.link {
            Link::Offline(why) => {
                ui.label(RichText::new(why).color(theme::colors().failed));
            }
            Link::Connecting => {
                ui.label(muted("Connecting to T3 Code…"));
            }
            _ => {}
        }
    }

    fn list(&mut self, ui: &mut egui::Ui, client: &Client, view: &State) {
        Self::connection_line(ui, view);
        if view.link == Link::Connected && view.agents.is_empty() {
            ui.add_space(8.0);
            ui.label("No open threads.");
            ui.label(muted("Threads you start in T3 Code show up here."));
        }
        if view.agents.iter().any(|a| a.phase == Phase::Working) {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        if !view.limits.is_empty() {
            let most = ui.available_height() * 0.4;
            egui::Panel::bottom("limits").frame(egui::Frame::new()).show_separator_line(false).show(ui, |ui| {
                ui.add_space(6.0);
                egui::CollapsingHeader::new(RichText::new("Plan limits").strong()).default_open(true).show_unindented(ui, |ui| {
                    ScrollArea::vertical().max_height(most).min_scrolled_height(most).show(ui, |ui| Self::limits(ui, &view.limits));
                });
            });
        }
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                for agent in &view.agents {
                    if Self::row(ui, agent).clicked() {
                        client.send(Cmd::Open(Some(agent.id.clone())));
                    }
                }
            });
        });
    }

    fn limits(ui: &mut egui::Ui, accounts: &[Account]) {
        let c = theme::colors();
        let now = jiff::Timestamp::now().as_millisecond();
        ui.spacing_mut().interact_size.y = 18.0;
        for account in accounts {
            ui.horizontal(|ui| {
                ui.label(&account.name);
                if let Some(plan) = &account.plan {
                    ui.add(egui::Label::new(muted(plan).small()).truncate());
                }
            });
            if let Some(note) = &account.note {
                ui.label(muted(note).small());
            }
            for w in &account.windows {
                let color = match w.percent() {
                    0 => c.failed,
                    _ if w.is_low() => c.attention,
                    _ => c.finished,
                };
                ui.horizontal(|ui| {
                    let cell = |ui: &mut egui::Ui, width: f32, text: RichText| {
                        let size = vec2(width, ui.spacing().interact_size.y);
                        ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_min_width(width);
                            ui.add(egui::Label::new(text.small()).truncate());
                        });
                    };
                    cell(ui, 92.0, muted(&w.label));
                    let bar = (ui.available_width() - 190.0).max(40.0);
                    let (rect, _) = ui.allocate_exact_size(vec2(bar, 6.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 3, c.line);
                    let filled = egui::Rect::from_min_size(rect.min, vec2(bar * w.left as f32 / 100.0, 6.0));
                    ui.painter().rect_filled(filled, 3, color);
                    cell(ui, 58.0, RichText::new(format!("{}% left", w.percent())).color(if w.is_low() { color } else { c.text }));
                    cell(ui, 112.0, muted(w.resets(now).unwrap_or_default()));
                });
            }
        }
    }

    fn row(ui: &mut egui::Ui, agent: &Agent) -> egui::Response {
        let (rect, response) =
            ui.allocate_exact_size(vec2(ui.available_width(), 54.0), egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Button,
                true,
                format!("{}, {}", agent.title, agent.phase.label()),
            )
        });
        let fill = if response.hovered() || response.has_focus() { theme::colors().hover } else { theme::colors().surface };
        ui.painter().rect_filled(rect, 6, fill);
        if response.has_focus() {
            ui.painter().rect_stroke(rect, 6, egui::Stroke::new(1.5, theme::colors().working), egui::StrokeKind::Inside);
        }
        let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 8.0))));
        row.spacing_mut().item_spacing.y = 4.0;
        row.spacing_mut().interact_size.y = 16.0;
        let truncated = |ui: &mut egui::Ui, text: RichText| {
            ui.add(egui::Label::new(text).truncate().selectable(false));
        };
        row.horizontal(|ui| {
            theme::dot(ui, theme::phase_color(agent.phase));
            truncated(ui, RichText::new(&agent.title).strong());
        });
        row.horizontal(|ui| {
            ui.add_space(16.0);
            let status = match agent.working_since {
                Some(since) => format!("{} for {}", agent.phase.label(), ago(since)),
                None => agent.phase.label().to_string(),
            };
            ui.label(RichText::new(status).small().color(theme::phase_color(agent.phase)));
            let from = if agent.subagent { format!("{} (subagent)", agent.project) } else { agent.project.clone() };
            truncated(ui, muted(from).small());
        });
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    }

    fn thread(&mut self, ui: &mut egui::Ui, client: &Client, view: &State) {
        let id = view.open.clone().unwrap();
        let agent = view.agents.iter().find(|a| a.id == id);
        Self::connection_line(ui, view);
        if let Some(agent) = agent {
            ui.horizontal(|ui| {
                theme::dot(ui, theme::phase_color(agent.phase));
                let status = match agent.working_since {
                    Some(since) => {
                        ui.ctx().request_repaint_after(Duration::from_secs(1));
                        format!("{} for {}", agent.phase.label(), ago(since))
                    }
                    None => agent.phase.label().into(),
                };
                ui.label(RichText::new(status).color(theme::phase_color(agent.phase)));
                ui.label(muted(format!("{}, {}", agent.project, agent.model)));
                if agent.phase == Phase::Working || agent.phase.needs_you() {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        self.stop_button(ui, client, view, &id)
                    });
                }
            });
        }
        ui.separator();

        // Requests and the reply box keep their place at the bottom; messages fill the rest.
        egui::Panel::bottom("reply")
            .frame(egui::Frame::new())
            .show_separator_line(false)
            .show(ui, |ui| {
                let requests = view.detail.as_ref().map(|d| d.requests.as_slice()).unwrap_or_default();
                for request in requests {
                    self.request(ui, client, view, &id, request);
                }
                self.reply(ui, client, view, &id);
            });
        egui::CentralPanel::default().frame(egui::Frame::new()).show(ui, |ui| {
            match (&view.detail, &view.detail_error) {
                (None, Some(why)) => {
                    ui.label(RichText::new(why).color(theme::colors().failed));
                }
                (None, None) => {
                    ui.label(muted("Loading…"));
                }
                (Some(detail), _) => {
                    ScrollArea::vertical().id_salt(&id).auto_shrink(false).stick_to_bottom(true).show(ui, |ui| {
                        for (i, entry) in detail.entries.iter().enumerate() {
                            ui.push_id(i, |ui| self.entry(ui, entry));
                        }
                        if let Some(error) = agent.filter(|a| a.phase == Phase::Failed).and_then(|a| a.error.as_ref()) {
                            ui.label(RichText::new(error).color(theme::colors().failed));
                        }
                    });
                }
            }
        });
    }

    fn entry(&mut self, ui: &mut egui::Ui, entry: &Entry) {
        match entry {
            Entry::User(text) => {
                egui::Frame::new().fill(theme::colors().surface).corner_radius(6).inner_margin(10).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(text);
                });
            }
            Entry::Agent(text) => {
                ui.scope(|ui| {
                    ui.spacing_mut().interact_size.y = 16.0;
                    CommonMarkViewer::new().show(ui, &mut self.markdown, text);
                });
            }
            Entry::Tool(line) => {
                ui.add(egui::Label::new(muted(line).small()).truncate());
            }
            Entry::Error(text) => {
                ui.label(RichText::new(text).color(theme::colors().failed));
            }
        }
        ui.add_space(4.0);
    }

    fn stop_button(&mut self, ui: &mut egui::Ui, client: &Client, view: &State, id: &str) {
        if view.stopping.contains(id) {
            ui.label(muted("Stopping…"));
            return;
        }
        let asked = self.confirm_stop.as_ref().is_some_and(|(t, at)| t == id && at.elapsed() < Duration::from_secs(4));
        if asked {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
            if ui.button(RichText::new("Stop this agent?").color(theme::colors().failed)).clicked() {
                self.confirm_stop = None;
                client.send(Cmd::Stop { thread: id.into() });
            }
        } else if ui.button("Stop").clicked() {
            self.confirm_stop = Some((id.into(), Instant::now()));
        }
    }

    fn request(&mut self, ui: &mut egui::Ui, client: &Client, view: &State, thread: &str, request: &Request) {
        let shown = *self.shown_at.entry(request.id().into()).or_insert_with(Instant::now);
        let armed = shown.elapsed() >= ARM_DELAY;
        if !armed {
            ui.ctx().request_repaint_after(ARM_DELAY - shown.elapsed());
        }
        let busy = view.answering.contains(request.id());
        let enabled = armed && !busy && view.link == Link::Connected;
        egui::Frame::new()
            .fill(theme::colors().surface)
            .stroke(egui::Stroke::new(1.0, theme::colors().attention))
            .corner_radius(6)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                match request {
                    Request::Elsewhere { why, .. } => {
                        ui.label(why);
                    }
                    Request::Approval { id, kind, prompt, reason, options } => {
                        ui.label(RichText::new(match kind.as_str() {
                            "command" => "Wants to run a command",
                            "file-change" => "Wants to change files",
                            "file-read" => "Wants to read files",
                            "mcp-elicitation" => "A tool is asking",
                            _ => "Wants permission",
                        }).strong());
                        if !prompt.is_empty() {
                            ScrollArea::vertical().id_salt(id).max_height(140.0).show(ui, |ui| {
                                ui.add(egui::Label::new(RichText::new(prompt).monospace()).wrap());
                            });
                        }
                        if let Some(reason) = reason {
                            ui.label(muted(reason));
                        }
                        for warning in options.iter().filter_map(|o| o.warning.as_ref()) {
                            ui.label(RichText::new(warning).color(theme::colors().failed));
                        }
                        ui.horizontal_wrapped(|ui| {
                            for Decision { decision, label, .. } in options {
                                let button = if decision == "accept" { primary(label) } else { Button::new(label) };
                                if ui.add_enabled(enabled, button).clicked() {
                                    client.send(Cmd::Approve {
                                        thread: thread.into(),
                                        request: id.clone(),
                                        decision: decision.clone(),
                                    });
                                }
                            }
                            if busy {
                                ui.label(muted("Sending…"));
                            }
                        });
                    }
                    Request::Questions { id, questions } => {
                        let mut answers = Map::new();
                        let mut complete = true;
                        ScrollArea::vertical().id_salt(id).max_height(260.0).show(ui, |ui| {
                            for q in questions {
                                let draft = self.answers.entry((id.clone(), q.id.clone())).or_default();
                                Self::question(ui, q, draft);
                                match answer(q, draft) {
                                    Some(value) => {
                                        answers.insert(q.id.clone(), value);
                                    }
                                    None => complete &= !q.required,
                                }
                            }
                        });
                        ui.horizontal(|ui| {
                            let label = if busy { "Sending…" } else { "Send answer" };
                            let ready = enabled && complete && !answers.is_empty();
                            if ui.add_enabled(ready, primary(label)).clicked() {
                                client.send(Cmd::Answer {
                                    thread: thread.into(),
                                    request: id.clone(),
                                    answers: Value::Object(answers),
                                });
                            }
                        });
                    }
                }
            });
        ui.add_space(6.0);
    }

    fn question(ui: &mut egui::Ui, q: &Question, draft: &mut Draft) {
        ui.label(RichText::new(&q.question).strong());
        for (i, choice) in q.choices.iter().enumerate() {
            let mut on = draft.picked.contains(&i);
            let clicked = if q.multi {
                ui.checkbox(&mut on, &choice.label).clicked()
            } else {
                ui.radio(on, &choice.label).clicked()
            };
            if clicked {
                draft.custom.clear();
                if !q.multi {
                    draft.picked = [i].into();
                } else if !draft.picked.remove(&i) {
                    draft.picked.insert(i);
                }
            }
            if !choice.description.is_empty() {
                ui.indent(i, |ui| ui.label(muted(&choice.description).small()));
            }
        }
        if q.custom {
            let hint = if q.choices.is_empty() { "Your answer" } else { "Or type your own answer" };
            let edit = TextEdit::singleline(&mut draft.custom).hint_text(hint).desired_width(f32::INFINITY);
            if ui.add(edit).changed() && !draft.custom.trim().is_empty() {
                draft.picked.clear();
            }
        }
        ui.add_space(4.0);
    }

    fn reply(&mut self, ui: &mut egui::Ui, client: &Client, view: &State, id: &str) {
        let delivery = view.replies.get(id);
        if delivery == Some(&Send::Sent) {
            self.replies.remove(id);
            client.state().replies.remove(id);
        }
        if let Some(Send::Failed(why)) = delivery {
            ui.label(RichText::new(why).color(theme::colors().failed));
        }
        let sending = delivery == Some(&Send::Sending);
        let text = self.replies.entry(id.into()).or_default();
        let edit_id = ui.scope_id().with(("reply", id));
        // Read Enter before the text box does; Shift+Enter still adds a line.
        let focused = ui.memory(|m| m.has_focus(edit_id));
        let enter = focused && ui.input_mut(|i| !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter));
        ui.horizontal(|ui| {
            let width = ui.available_width() - 64.0;
            ui.add_enabled(
                !sending,
                TextEdit::multiline(text).id(edit_id).hint_text("Reply").desired_rows(2).desired_width(width),
            );
            let ready = !sending && !text.trim().is_empty() && view.link == Link::Connected;
            let label = if sending { "Sending" } else { "Send" };
            if (ui.add_enabled(ready, Button::new(label)).clicked() || enter) && ready {
                client.send(Cmd::Reply { thread: id.into(), text: text.trim().into() });
            }
        });
    }

    /// Returns whether anything changed.
    fn theme(ui: &mut egui::Ui, settings: &mut Settings) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            for (theme, name) in Theme::ALL {
                if ui.radio(settings.theme == theme, name).clicked() && settings.theme != theme {
                    settings.set_theme(theme);
                    changed = true;
                }
            }
        });
        if settings.theme != Theme::Custom {
            return changed;
        }
        let colors = settings.custom_colors.get_or_insert_default();
        egui::Grid::new("colors").num_columns(2).show(ui, |ui| {
            for (name, color) in [
                ("Background", &mut colors.background),
                ("Text", &mut colors.text),
                ("Needs you, main buttons", &mut colors.attention),
                ("Working, links", &mut colors.working),
                ("Finished", &mut colors.finished),
                ("Failed, errors", &mut colors.failed),
            ] {
                let label = ui.label(name);
                changed |= ui.color_edit_button_srgb(color).labelled_by(label.id).changed();
                ui.end_row();
            }
        });
        if theme::Palette::new(colors).adjusted {
            ui.label(muted("Some colors are too close to the background to read, so they are shown with more contrast."));
        }
        ui.horizontal(|ui| {
            ui.label(muted("Reset to"));
            for (name, preset) in [("Dark colors", Colors::DARK), ("Light colors", Colors::LIGHT)] {
                if ui.button(name).clicked() {
                    *colors = preset;
                    changed = true;
                }
            }
        });
        changed
    }

    fn settings(&mut self, ui: &mut egui::Ui, client: &Client, view: &State, settings: &mut Settings, actions: &mut Actions) {
        ui.label(RichText::new("Hotkey").strong());
        ui.horizontal_wrapped(|ui| {
            if self.recording {
                match self.combo.held() {
                    Some(held) => ui.label(held),
                    None => ui.label("Press the new shortcut, or Esc to cancel."),
                };
            } else {
                ui.label(&settings.hotkey);
                if ui.button("Change").clicked() {
                    self.recording = true;
                    self.combo = Combo::default();
                    self.hotkey_error = None;
                }
            }
        });
        if self.recording {
            let done = ui.input(|i| self.combo.read(&i.events, i.modifiers));
            match done {
                Some(Ok(hotkey)) => {
                    self.recording = false;
                    self.hotkey_error = None;
                    actions.hotkey = Some(hotkey);
                }
                Some(Err(why)) => self.hotkey_error = Some(why.into()),
                None => {}
            }
        }
        if let Some(why) = &self.hotkey_error {
            ui.label(RichText::new(why).color(theme::colors().failed));
        }
        ui.add_space(10.0);

        ui.label(RichText::new("Theme").strong());
        actions.settings_changed |= Self::theme(ui, settings);
        ui.add_space(10.0);

        ui.label(RichText::new("Status strip").strong());
        actions.settings_changed |= ui.checkbox(&mut settings.strip, "Show it over the game").changed();
        if settings.strip {
            let current = |c| settings.strip_spot.is_none() && c == settings.strip_corner;
            let shown = Corner::ALL.iter().find(|(c, _)| current(*c)).map_or("Where you put it", |(_, n)| n);
            let picked = egui::ComboBox::from_id_salt("corner")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    Corner::ALL.into_iter().filter(|(c, name)| ui.selectable_label(current(*c), *name).clicked()).last()
                })
                .inner
                .flatten();
            if let Some((corner, _)) = picked {
                settings.strip_corner = corner;
                settings.strip_spot = None;
                actions.settings_changed = true;
            }
            ui.label(muted("Drag the strip to move it while Settings is open. Otherwise clicks go through it to the game."));
        }
        ui.add_space(10.0);

        ui.label(RichText::new("Connection").strong());
        Self::connection_line(ui, view);
        match &settings.base_url {
            Some(url) if !matches!(view.link, Link::Unpaired | Link::Pairing) => {
                ui.label(url.trim_end_matches('/'));
                if ui.button("Disconnect").clicked() {
                    client.send(Cmd::Unpair);
                    self.settings_open = false;
                }
            }
            _ => {
                ui.label(muted("Not connected."));
            }
        }
        ui.add_space(16.0);
        if ui.button("Quit T3 Overlay").clicked() {
            actions.quit = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3_overlay::model::Choice;

    #[test]
    fn hotkeys_never_take_a_plain_key() {
        assert_eq!(hotkey_from(Key::W, Modifiers::NONE), None);
        assert_eq!(hotkey_from(Key::W, Modifiers::SHIFT), None);
        assert_eq!(hotkey_from(Key::F9, Modifiers::NONE).as_deref(), Some("F9"));
        for (key, want) in [
            (Key::Space, "Ctrl+Space"),
            (Key::Backtick, "Ctrl+Backquote"),
            (Key::T, "Ctrl+T"),
            (Key::Num1, "Ctrl+1"),
            (Key::OpenBracket, "Ctrl+BracketLeft"),
        ] {
            assert_eq!(hotkey_from(key, Modifiers { ctrl: true, ..Modifiers::NONE }).as_deref(), Some(want));
        }
        assert!(t3_overlay::settings::DEFAULT_HOTKEY.parse::<HotKey>().is_ok());
    }

    #[test]
    fn records_the_whole_combo_in_any_order() {
        let (ctrl, shift) = (Modifiers { ctrl: true, ..Modifiers::NONE }, Modifiers { shift: true, ..Modifiers::NONE });
        let both = ctrl | shift;
        let event = |key, pressed, modifiers| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
        let record = |steps: &[(Key, bool, Modifiers)]| {
            let mut combo = Combo::default();
            // `modifiers` is what is held after the step; the event itself can still carry the old ones.
            let mut before = Modifiers::NONE;
            steps.iter().find_map(|(key, pressed, after)| {
                combo.read(&[event(*key, *pressed, std::mem::replace(&mut before, *after))], *after)
            })
        };
        let ok = |s: &str| Some(Ok(s.to_string()));
        assert_eq!(
            record(&[(Key::ControlLeft, true, ctrl), (Key::ShiftLeft, true, both), (Key::K, true, both), (Key::K, false, both)]),
            ok("Ctrl+Shift+K")
        );
        // All at once, with the function key first.
        assert_eq!(
            record(&[(Key::F9, true, Modifiers::NONE), (Key::ControlLeft, true, ctrl), (Key::ControlLeft, false, Modifiers::NONE)]),
            ok("Ctrl+F9")
        );
        // A modifier pressed and let go before doesn't count.
        assert_eq!(
            record(&[
                (Key::ShiftLeft, true, shift),
                (Key::ShiftLeft, false, Modifiers::NONE),
                (Key::F9, true, Modifiers::NONE),
                (Key::F9, false, Modifiers::NONE),
            ]),
            ok("F9")
        );
        assert_eq!(record(&[(Key::ControlLeft, true, ctrl), (Key::ShiftLeft, true, both), (Key::ShiftLeft, false, ctrl)]), None);
        assert!(matches!(
            record(&[(Key::ControlLeft, true, ctrl), (Key::K, true, ctrl), (Key::L, true, ctrl), (Key::K, false, ctrl)]),
            Some(Err(_))
        ));
        assert_eq!(hotkey_from(Key::ShiftLeft, ctrl), None);
    }

    #[test]
    fn shortcuts_keep_the_key_under_a_shifted_symbol() {
        let both = Modifiers { ctrl: true, shift: true, ..Modifiers::NONE };
        for (key, physical, want) in [
            (Key::Exclamationmark, Key::Num1, "Ctrl+Shift+1"),
            (Key::Questionmark, Key::Slash, "Ctrl+Shift+Slash"),
            (Key::Plus, Key::Equals, "Ctrl+Shift+Equal"),
            (Key::OpenCurlyBracket, Key::OpenBracket, "Ctrl+Shift+BracketLeft"),
            // German keyboards have / on the 7 key.
            (Key::Slash, Key::Num7, "Ctrl+Shift+7"),
            // On French ones the A key sits where Q is on others.
            (Key::A, Key::Q, "Ctrl+Shift+A"),
            // The number pad without Num Lock.
            (Key::End, Key::Num1, "Ctrl+Shift+End"),
        ] {
            let event = |pressed| egui::Event::Key {
                key, physical_key: Some(physical), pressed, repeat: false, modifiers: both,
            };
            assert_eq!(Combo::default().read(&[event(true), event(false)], both), Some(Ok(want.into())));
        }
    }

    #[test]
    fn hotkeys_leave_the_clipboard_alone() {
        let ctrl = Modifiers { ctrl: true, ..Modifiers::NONE };
        let event = |key, pressed, modifiers| egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers };
        let refused = |events: &[egui::Event]| Combo::default().read(events, ctrl) == Some(Err(CLIPBOARD));
        assert!(refused(&[egui::Event::Copy]));
        assert!(refused(&[egui::Event::Cut]));
        assert!(refused(&[egui::Event::Paste("text".into())]));
        // With an empty clipboard.
        assert!(refused(&[event(Key::ControlLeft, true, ctrl), event(Key::V, false, ctrl)]));
        // C first, so it arrives as a key.
        assert!(refused(&[
            event(Key::C, true, Modifiers::NONE),
            event(Key::ControlLeft, true, ctrl),
            event(Key::C, false, ctrl),
        ]));
        let shift = Modifiers { shift: true, ..ctrl };
        assert_eq!(
            Combo::default().read(&[event(Key::C, true, shift), event(Key::C, false, shift)], shift),
            Some(Ok("Ctrl+Shift+C".into()))
        );
    }

    #[test]
    fn answers_take_the_shape_t3_expects() {
        let choice = |v: &str| Choice { label: v.into(), description: String::new(), value: v.into() };
        let mut q = Question {
            id: "q".into(), question: "?".into(), choices: vec![choice("a"), choice("b")],
            multi: false, min_selections: 1, custom: true, required: true,
        };
        let mut d = Draft::default();
        assert_eq!(answer(&q, &d), None);
        d.picked.insert(1);
        assert_eq!(answer(&q, &d), Some(json!("b")));
        d.custom = " mine ".into();
        assert_eq!(answer(&q, &d), Some(json!("mine")));
        q.multi = true;
        q.min_selections = 2;
        d.custom.clear();
        assert_eq!(answer(&q, &d), None);
        d.picked.insert(0);
        assert_eq!(answer(&q, &d), Some(json!(["a", "b"])));
    }
}

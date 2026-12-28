#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod panel;
mod platform;
mod strip;
mod theme;

use eframe::egui::{self, ViewportBuilder, ViewportCommand, ViewportId};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState, hotkey::HotKey};
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, channel},
    },
    time::Duration,
};
use t3_overlay::{
    client::{Client, Cmd, Credentials, Link},
    model::Phase,
    settings::Settings,
};

/// Set by the hotkey or by starting the app again; read on the next frame.
static TOGGLE: AtomicBool = AtomicBool::new(false);
static SHOW: AtomicBool = AtomicBool::new(false);
const PANEL_TITLE: &str = "T3 Overlay";
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

fn wake() {
    if let Some(ctx) = CONTEXT.get() {
        ctx.request_repaint_of(ViewportId::ROOT);
    }
}

struct App {
    settings: Arc<Mutex<Settings>>,
    client: Client,
    strip: strip::Strip,
    panel: panel::Panel,
    open: bool,
    /// Place the panel window on its next frame, because it is just being created.
    place_panel: bool,
    /// Bring the panel back within its screen once its window exists.
    fit_panel: bool,
    /// Frames left to try to bring the panel to the front.
    focus_tries: u8,
    before: Option<platform::Focus>,
    panel_focused: bool,
    hotkeys: Option<GlobalHotKeyManager>,
    hotkey: Option<HotKey>,
    /// The hotkey is let go while a new one is recorded, and has to be taken back after.
    hotkey_released: bool,
    /// Settings changed since they were last written to disk.
    unsaved: bool,
    /// The finished thread already marked as read, so it is reported once.
    marked_read: Option<(String, i64)>,
    tray: Receiver<platform::TrayAction>,
    _tray: Option<platform::Tray>,
}

fn panel_id() -> ViewportId {
    ViewportId::from_hash_of("panel")
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::install(&cc.egui_ctx);
        let _ = CONTEXT.set(cc.egui_ctx.clone());
        let settings = Settings::load();
        theme::apply(&cc.egui_ctx, &settings.colors());
        let saved = settings.base_url.clone().zip(settings.token()).map(|(base_url, token)| Credentials { base_url, token });
        let paired = saved.is_some();
        let settings = Arc::new(Mutex::new(settings));

        let store = settings.clone();
        let client = Client::start(
            saved,
            Box::new(move |creds| {
                let mut s = store.lock().unwrap();
                s.base_url = creds.map(|c| c.base_url.clone());
                s.set_token(creds.map(|c| c.token.as_str()));
                if let Err(e) = s.save() {
                    eprintln!("Couldn't save settings: {e}");
                }
            }),
            Box::new(wake),
        );

        GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
            if e.state() == HotKeyState::Pressed {
                TOGGLE.store(true, Ordering::Relaxed);
                wake();
            }
        }));
        let (sender, tray) = channel();
        let mut app = Self {
            settings,
            client,
            strip: Default::default(),
            panel: Default::default(),
            open: false,
            place_panel: false,
            fit_panel: false,
            focus_tries: 0,
            before: None,
            panel_focused: false,
            hotkeys: GlobalHotKeyManager::new().ok(),
            hotkey: None,
            hotkey_released: false,
            unsaved: false,
            marked_read: None,
            tray,
            _tray: platform::tray(sender, wake),
        };
        let wanted = app.settings.lock().unwrap().hotkey.clone();
        if !app.register(&wanted) || !paired {
            // Without a working hotkey or a connection there is nothing to do but set up.
            app.show();
        }
        app
    }

    fn register(&mut self, text: &str) -> bool {
        let Some(manager) = &self.hotkeys else {
            self.panel.hotkey_error = Some("Shortcuts aren't available here.".into());
            return false;
        };
        let Ok(hotkey) = text.parse::<HotKey>() else { return false };
        if let Some(old) = self.hotkey.take() {
            let _ = manager.unregister(old);
        }
        if manager.register(hotkey).is_err() {
            self.panel.hotkey_error = Some(format!("Another program already uses {text}. Pick a different shortcut in Settings."));
            return false;
        }
        self.hotkey = Some(hotkey);
        self.panel.hotkey_error = None;
        true
    }

    fn show(&mut self) {
        if !self.panel_focused {
            self.before = Some(platform::remember_focus());
        }
        if !self.open {
            self.client.send(Cmd::RefreshLimits);
        }
        self.place_panel |= !self.open;
        self.fit_panel |= !self.open;
        self.open = true;
        self.focus_tries = 10;
    }

    fn hide(&mut self) {
        self.panel.settings_open = false;
        // Closing while a new hotkey is recorded keeps the old one.
        self.panel.recording = false;
        if std::mem::take(&mut self.hotkey_released) {
            let hotkey = self.settings.lock().unwrap().hotkey.clone();
            self.register(&hotkey);
        }
        self.open = false;
        // Give focus back only if the panel had it; otherwise the user has moved on already.
        if let Some(before) = self.before.take().filter(|_| self.panel_focused) {
            platform::restore_focus(before);
        }
        self.panel_focused = false;
    }

    /// Puts changed settings to use. `write` puts them on disk.
    fn keep(&mut self, settings: &Settings) {
        let mut stored = self.settings.lock().unwrap();
        // The connection thread owns the pairing; copy everything else.
        let mut next = stored.clone();
        next.hotkey = settings.hotkey.clone();
        next.strip = settings.strip;
        next.strip_corner = settings.strip_corner;
        next.strip_spot = settings.strip_spot;
        next.theme = settings.theme;
        next.custom_colors = settings.custom_colors;
        next.panel_pos = settings.panel_pos;
        next.panel_size = settings.panel_size;
        *stored = next;
        self.unsaved = true;
    }

    fn write(&mut self) {
        if let Err(e) = self.settings.lock().unwrap().save() {
            eprintln!("Couldn't save settings: {e}");
        }
        self.unsaved = false;
    }

    fn save(&mut self, settings: &Settings) {
        self.keep(settings);
        self.write();
    }

    /// A thread that finishes while its messages are on screen has been read.
    fn mark_read(&mut self) {
        let finished = {
            let s = self.client.state();
            let open = s.open.as_ref().filter(|_| s.link == Link::Connected);
            open.and_then(|id| s.agents.iter().find(|a| &a.id == id && a.phase == Phase::Finished))
                .map(|a| (a.id.clone(), a.updated_at))
        };
        if let Some(finished) = finished && self.marked_read.as_ref() != Some(&finished) {
            self.client.send(Cmd::Open(Some(finished.0.clone())));
            self.marked_read = Some(finished);
        }
    }

    fn panel_window(&mut self, ctx: &egui::Context) {
        let mut settings = self.settings.lock().unwrap().clone();
        let mut builder = ViewportBuilder::default()
            .with_title(PANEL_TITLE)
            .with_active(false)
            .with_has_shadow(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_taskbar(false)
            .with_resizable(true)
            .with_min_inner_size([360.0, 380.0])
            .with_icon(theme::icon());
        // Only on opening: repeating these would undo the user's own move or resize.
        if std::mem::take(&mut self.place_panel) {
            builder = builder.with_inner_size(settings.panel_size);
            let screen = ctx.input(|i| i.viewport().monitor_size);
            if let Some(pos) = settings.panel_pos {
                builder = builder.with_position(pos);
            } else if let Some(screen) = screen {
                let size = egui::Vec2::from(settings.panel_size);
                builder = builder.with_position(((screen - size) / 2.0).to_pos2());
            }
        }
        let (client, panel) = (&self.client, &mut self.panel);
        let (actions, focused, close, rects, dragging) = ctx.show_viewport_immediate(panel_id(), builder, |ui, _| {
            let actions = panel.ui(ui, client, &mut settings);
            ui.input(|i| {
                let v = i.viewport();
                (actions, v.focused == Some(true), v.close_requested(), (v.outer_rect, v.inner_rect), i.pointer.any_down())
            })
        });
        self.panel_focused = focused;
        // The screen may have become smaller since the size and place were saved.
        if self.fit_panel {
            self.fit_panel = !platform::fit_to_screen(PANEL_TITLE);
        }
        if self.focus_tries > 0 {
            #[cfg(windows)]
            let done = platform::bring_forward(PANEL_TITLE);
            #[cfg(not(windows))]
            let done = {
                ctx.send_viewport_cmd_to(panel_id(), ViewportCommand::Focus);
                focused
            };
            self.focus_tries = if done { 0 } else { self.focus_tries - 1 };
            ctx.request_repaint_after(Duration::from_millis(30));
        }

        if let (Some(outer), Some(inner)) = rects {
            settings.panel_pos = Some(outer.min.into());
            settings.panel_size = inner.size().into();
            // Written with the next save, or when the app closes.
            let mut stored = self.settings.lock().unwrap();
            (stored.panel_pos, stored.panel_size) = (settings.panel_pos, settings.panel_size);
        }
        if let Some(hotkey) = &actions.hotkey {
            self.hotkey_released = false;
            let old = settings.hotkey.clone();
            if self.register(hotkey) {
                settings.hotkey = hotkey.clone();
            } else {
                let why = self.panel.hotkey_error.take();
                self.register(&old);
                self.panel.hotkey_error = why;
            }
            self.save(&settings);
        } else if actions.recording {
            self.hotkey_released = true;
            if let (Some(manager), Some(old)) = (&self.hotkeys, self.hotkey.take()) {
                let _ = manager.unregister(old);
            }
        } else if std::mem::take(&mut self.hotkey_released) {
            // Recording was cancelled.
            self.register(&settings.hotkey.clone());
        }
        if actions.settings_changed {
            self.keep(&settings);
            ctx.request_repaint();
        }
        // Dragging in a color picker changes settings every frame; write once it ends.
        if self.unsaved && !dragging {
            self.write();
        }
        if actions.close || close {
            self.save(&settings);
            self.hide();
            ctx.request_repaint();
        }
        if actions.quit {
            self.save(&settings);
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.write();
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        while let Ok(action) = self.tray.try_recv() {
            match action {
                platform::TrayAction::Open => self.show(),
                platform::TrayAction::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
            }
        }
        if SHOW.swap(false, Ordering::Relaxed) {
            self.show();
        }
        if TOGGLE.swap(false, Ordering::Relaxed) {
            // With the panel open but the game in front, the hotkey comes back to the panel.
            if self.open && self.panel_focused { self.hide() } else { self.show() }
        }

        let (strip, corner, spot, hotkey) = {
            let s = self.settings.lock().unwrap();
            theme::apply(&ctx, &s.colors());
            (s.strip, s.strip_corner, s.strip_spot, s.hotkey.clone())
        };
        let movable = strip && self.open && self.panel.settings_open;
        platform::style_strip(frame, movable);
        let dropped = {
            let state = self.client.state();
            let watching = state.open.as_deref().filter(|_| self.open && self.panel_focused);
            self.strip.observe(&state, watching);
            self.strip.ui(ui, &state, &strip::Look { enabled: strip, corner, spot, movable, hotkey: &hotkey })
        };
        if dropped.is_some() {
            self.settings.lock().unwrap().strip_spot = dropped;
            self.write();
        }
        if self.open {
            if self.panel_focused {
                self.mark_read();
            }
            self.panel_window(&ctx);
        }
        // Keeps the strip honest even if a wake-up is ever missed.
        ctx.request_repaint_after(Duration::from_secs(30));
    }
}

fn main() -> eframe::Result {
    if !platform::first_instance(|| {
        SHOW.store(true, Ordering::Relaxed);
        wake();
    }) {
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title("T3 Overlay status")
            .with_has_shadow(false)
            .with_decorations(false)
            .with_transparent(true)
            .with_always_on_top()
            .with_mouse_passthrough(true)
            .with_active(false)
            .with_taskbar(false)
            .with_resizable(false)
            .with_inner_size([240.0, 32.0])
            .with_icon(theme::icon()),
        ..Default::default()
    };
    eframe::run_native("T3 Overlay", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}

//! The small always-visible strip: counts, and a short notice when an agent changes state.
//! Clicks pass through it to the game.
use crate::{platform, theme};
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Vec2};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use t3_overlay::{
    client::{Link, State},
    model::{Agent, Phase},
    settings::{Corner, Spot},
};

const SHOW_FOR: Duration = Duration::from_secs(8);
const MARGIN: f32 = 16.0;

struct Notice {
    thread: String,
    title: String,
    phase: Phase,
    until: Instant,
}

#[derive(Default)]
pub struct Strip {
    seen: Option<HashMap<String, Phase>>,
    notices: Vec<Notice>,
    placed: Option<(Pos2, Vec2)>,
    drag: Option<Drag>,
    movable: bool,
}

/// Both in screen pixels, from when the strip was picked up.
struct Drag {
    cursor: Vec2,
    strip: Vec2,
}

/// How to show the strip.
pub struct Look<'a> {
    pub enabled: bool,
    pub corner: Corner,
    pub spot: Option<Spot>,
    /// The user may drag it now, instead of clicks falling through.
    pub movable: bool,
    pub hotkey: &'a str,
}

fn announces(before: Option<Phase>, now: Phase) -> bool {
    before != Some(now) && (now.needs_you() || matches!(now, Phase::Finished | Phase::Failed))
}

impl Strip {
    /// Notes which agents changed since the last call.
    pub fn observe(&mut self, state: &State, watching: Option<&str>) {
        if !state.loaded {
            return;
        }
        let now: HashMap<String, Phase> = state.agents.iter().map(|a| (a.id.clone(), a.phase)).collect();
        if let Some(seen) = self.seen.take() {
            for agent in &state.agents {
                if announces(seen.get(&agent.id).copied(), agent.phase) && watching != Some(&agent.id) {
                    self.push(agent);
                }
            }
        }
        // A notice about something already dealt with is only noise.
        self.notices.retain(|n| now.get(&n.thread) == Some(&n.phase));
        self.seen = Some(now);
    }

    fn push(&mut self, agent: &Agent) {
        self.notices.retain(|n| n.thread != agent.id);
        self.notices.insert(
            0,
            Notice {
                thread: agent.id.clone(),
                title: agent.title.clone(),
                phase: agent.phase,
                until: Instant::now() + SHOW_FOR,
            },
        );
        self.notices.truncate(3);
    }

    /// Returns the new place when the user has just dropped the strip somewhere.
    pub fn ui(&mut self, ui: &mut egui::Ui, state: &State, look: &Look) -> Option<Spot> {
        let hotkey = look.hotkey;
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        self.notices.retain(|n| n.until > now);
        if let Some(next) = self.notices.iter().map(|n| n.until).min() {
            ctx.request_repaint_after(next - now);
        }

        let count = |f: fn(Phase) -> bool| state.agents.iter().filter(|a| f(a.phase)).count();
        let mut parts: Vec<(Color32, String)> = Vec::new();
        match &state.link {
            Link::Connected => {
                let (needs, failed) = (count(Phase::needs_you), count(|p| p == Phase::Failed));
                let (working, done) = (count(|p| p == Phase::Working), count(|p| p == Phase::Finished));
                if needs > 0 {
                    parts.push((theme::colors().attention, format!("{needs} need{} you", if needs == 1 { "s" } else { "" })));
                }
                if working > 0 {
                    parts.push((theme::colors().working, format!("{working} working")));
                }
                if done > 0 {
                    parts.push((theme::colors().finished, format!("{done} finished")));
                }
                if failed > 0 {
                    parts.push((theme::colors().failed, format!("{failed} failed")));
                }
                if parts.is_empty() {
                    parts.push((theme::colors().muted, "No agents working".into()));
                }
                let now = jiff::Timestamp::now().as_millisecond();
                for account in &state.limits {
                    if let Some(w) = account.running_low(now) {
                        let label = w.label.to_lowercase();
                        parts.push(match w.percent() {
                            0 => (theme::colors().failed, format!("{} {label} limit reached", account.name)),
                            left => (theme::colors().attention, format!("{} {label} {left}% left", account.name)),
                        });
                    }
                }
            }
            Link::Offline(_) => parts.push((theme::colors().failed, "T3 Code offline".into())),
            Link::Connecting | Link::Pairing => parts.push((theme::colors().muted, "Connecting to T3 Code".into())),
            Link::Unpaired => parts.push((theme::colors().muted, format!("Not connected. Press {hotkey}"))),
        }

        // The root window drives the whole app, so turning the strip off shrinks it to a clear pixel.
        let size = if look.enabled { self.paint(ui, &parts, look) } else { Vec2::splat(1.0) };
        if self.movable != look.movable {
            self.movable = look.movable;
            self.drag = None;
            // On Windows `platform::style_strip` does this.
            #[cfg(not(windows))]
            ctx.send_viewport_cmd(egui::ViewportCommand::MousePassthrough(!look.movable));
        }
        let dropped = if look.movable { self.drag(ui, size) } else { None };
        if self.drag.is_none() && dropped.is_none() {
            self.place(&ctx, size, look);
        }
        dropped
    }

    fn drag(&mut self, ui: &mut egui::Ui, size: Vec2) -> Option<Spot> {
        let ctx = ui.ctx().clone();
        let area = Rect::from_min_size(ui.max_rect().min, size);
        let grip = ui.interact(area, ui.scope_id().with("move"), egui::Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
        let scale = ctx.pixels_per_point();
        let window = ctx.input(|i| i.viewport().outer_rect)?.min.to_vec2() * scale;
        // Measured on the screen, not in the window, because the window moves along.
        let cursor = platform::cursor()
            .map(Vec2::from)
            .or_else(|| Some(window + ctx.pointer_latest_pos()?.to_vec2() * scale))?;
        if grip.drag_started() {
            self.drag = Some(Drag { cursor, strip: window });
        }
        let drag = self.drag.as_ref()?;
        let to = drag.strip + cursor - drag.cursor;
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition((to / scale).to_pos2()));
        if grip.dragged() {
            return None;
        }
        self.drag = None;
        let screen = ctx.input(|i| i.viewport().monitor_size)? * scale;
        Some(Spot::new(to.into(), (size * scale).into(), screen.into()))
    }

    fn paint(&mut self, ui: &mut egui::Ui, parts: &[(Color32, String)], look: &Look) -> Vec2 {
        let hotkey = look.hotkey;
        const PAD: Vec2 = Vec2::new(12.0, 7.0);
        const GAP: f32 = 14.0;
        let origin = ui.max_rect().min;
        let painter = ui.painter().clone();
        let font = FontId::proportional(13.0);
        let small = FontId::proportional(12.0);

        let labels: Vec<_> = parts
            .iter()
            .map(|(color, text)| (*color, painter.layout_no_wrap(text.clone(), font.clone(), theme::colors().text)))
            .collect();
        let row = labels.iter().map(|(_, g)| g.size().y).fold(0.0, f32::max);
        let counts_width = labels.iter().map(|(_, g)| g.size().x + 14.0).sum::<f32>()
            + GAP * (labels.len().saturating_sub(1)) as f32;

        let notices: Vec<_> = self
            .notices
            .iter()
            .map(|n| {
                let mut job = egui::text::LayoutJob::simple_singleline(n.title.clone(), font.clone(), theme::colors().text);
                job.wrap = egui::text::TextWrapping::truncate_at_width(300.0);
                let title = painter.layout_job(job);
                let line = if n.phase.needs_you() {
                    format!("{}. Press {hotkey}", n.phase.label())
                } else {
                    n.phase.label().to_string()
                };
                let color = theme::phase_color(n.phase);
                (color, title, painter.layout_no_wrap(line, small.clone(), color))
            })
            .collect();

        let width = notices
            .iter()
            .map(|(_, a, b)| a.size().x.max(b.size().x) + 14.0)
            .fold(counts_width, f32::max)
            + PAD.x * 2.0;
        let notice_height = |a: f32, b: f32| a + b + 2.0 + PAD.y * 2.0;
        let height = row
            + PAD.y * 2.0
            + notices.iter().map(|(_, a, b)| notice_height(a.size().y, b.size().y)).sum::<f32>();
        let size = Vec2::new(width.ceil(), height.ceil());

        painter.rect(
            Rect::from_min_size(origin, size),
            8,
            theme::colors().bg.gamma_multiply(0.93),
            egui::Stroke::new(1.0, if look.movable { theme::colors().attention } else { theme::colors().line }),
            egui::StrokeKind::Inside,
        );
        let mut x = origin.x + PAD.x;
        let y = origin.y + PAD.y;
        for (color, galley) in labels {
            painter.circle_filled(Pos2::new(x + 4.0, y + row / 2.0), 4.0, color);
            let w = galley.size().x;
            painter.galley(Pos2::new(x + 14.0, y), galley, theme::colors().text);
            x += w + 14.0 + GAP;
        }
        let mut top = y + row + PAD.y;
        for (color, title, line) in notices {
            painter.hline(origin.x + 1.0..=origin.x + size.x - 1.0, top, egui::Stroke::new(1.0, theme::colors().line));
            let (a, b) = (title.size().y, line.size().y);
            painter.circle_filled(Pos2::new(origin.x + PAD.x + 4.0, top + PAD.y + a / 2.0), 4.0, color);
            painter.galley(Pos2::new(origin.x + PAD.x + 14.0, top + PAD.y), title, theme::colors().text);
            painter.galley(Pos2::new(origin.x + PAD.x + 14.0, top + PAD.y + a + 2.0), line, color);
            top += notice_height(a, b);
        }
        size
    }

    fn place(&mut self, ctx: &egui::Context, size: Vec2, look: &Look) {
        let corner = look.corner;
        let Some(screen) = ctx.input(|i| i.viewport().monitor_size) else { return };
        let x = match corner {
            Corner::TopLeft | Corner::BottomLeft => MARGIN,
            Corner::TopCenter => (screen.x - size.x) / 2.0,
            Corner::TopRight | Corner::BottomRight => screen.x - size.x - MARGIN,
        };
        let y = match corner {
            Corner::BottomLeft | Corner::BottomRight => screen.y - size.y - 56.0,
            _ => MARGIN,
        };
        let at = match look.spot {
            Some(spot) => {
                let scale = ctx.pixels_per_point();
                (Vec2::from(spot.min((size * scale).into())) / scale).to_pos2()
            }
            None => Pos2::new(x.round(), y.round()),
        };
        let target = (at, size);
        if self.placed != Some(target) {
            self.placed = Some(target);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(target.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announces_only_changes_that_matter() {
        assert!(announces(Some(Phase::Working), Phase::NeedsApproval));
        assert!(announces(Some(Phase::Working), Phase::Finished));
        assert!(announces(None, Phase::Failed));
        assert!(!announces(Some(Phase::NeedsAnswer), Phase::NeedsAnswer));
        assert!(!announces(Some(Phase::Finished), Phase::Idle));
        assert!(!announces(Some(Phase::Idle), Phase::Working));
    }
}

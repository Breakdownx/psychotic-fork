//! «Связь с нейросетями»: runs `ai_reach` off the paint thread and shows where
//! each connection stops.

use std::sync::mpsc::{channel, Receiver};
use std::time::Instant;

use eframe::egui;

use crate::ai_reach::{Outcome, Report};
use crate::gui::{theme, widgets, App};
use crate::ops::Level;

#[derive(Default)]
pub(super) enum State {
    #[default]
    Idle,
    Running(Receiver<Report>),
    Done(Report, Instant),
}

pub(super) fn reach_card(app: &mut App, ui: &mut egui::Ui) {
    if let State::Running(rx) = &app.main_view.reach {
        if let Ok(report) = rx.try_recv() {
            journal(app, &report);
            app.main_view.reach = State::Done(report, Instant::now());
        }
    }
    if draw(ui, &app.main_view.reach) {
        start(app, ui.ctx());
    }
}

fn start(app: &mut App, ctx: &egui::Context) {
    let (tx, rx) = channel();
    let ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("ai-reach".into())
        .spawn(move || {
            let _ = tx.send(crate::ai_reach::run());
            ctx.request_repaint();
        });
    if spawned.is_ok() {
        app.main_view.reach = State::Running(rx);
    }
}

/// The journal keeps what a support thread needs: the verdict and every row.
fn journal(app: &mut App, report: &Report) {
    let advice = report.advice();
    let level = if advice.ok { Level::Ok } else { Level::Warn };
    app.log.push(level, format!("Связь с нейросетями: {}", advice.title));
    for line in report.lines() {
        app.log.push(Level::Info, line);
    }
}

/// Draws the card. True when «Проверить связь» was pressed.
fn draw(ui: &mut egui::Ui, state: &State) -> bool {
    let colors = theme::palette(ui);
    let running = matches!(state, State::Running(_));
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(
            egui::RichText::new("Связь с нейросетями")
                .size(13.0)
                .color(colors.muted),
        );
        match state {
            State::Idle => widgets::hint(
                ui,
                "Проверяет по шагам, где обрывается связь с Gemini, ChatGPT, Claude и Hugging Face: \
                 DNS, подключение, TLS, загрузка, ответ сервиса. Подскажет, что мешает: провайдер, \
                 VPN или сам сервис.",
            ),
            State::Running(_) => {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new().size(14.0));
                    ui.label("Проверяю: DNS, подключение, TLS, загрузка…");
                });
            }
            State::Done(report, at) => {
                let advice = report.advice();
                let color = if advice.ok { colors.ok } else { colors.warn };
                ui.horizontal_wrapped(|ui| {
                    widgets::dot(ui, color);
                    ui.label(egui::RichText::new(&advice.title).size(14.0).color(color));
                });
                ui.label(egui::RichText::new(&advice.detail).size(13.0));
                ui.add_space(2.0);
                for (probe, line) in report.probes.iter().zip(report.lines()) {
                    let dot = match probe.outcome {
                        Outcome::Ok { .. } | Outcome::Challenge => colors.ok,
                        _ if probe.outcome.reached() => colors.warn,
                        _ => colors.bad,
                    };
                    ui.horizontal_wrapped(|ui| {
                        widgets::dot(ui, dot);
                        ui.label(egui::RichText::new(line).size(12.5).color(colors.muted));
                    });
                }
                widgets::hint(
                    ui,
                    &format!(
                        "Проверено {}",
                        crate::tui::status::ago_text(at.elapsed())
                    ),
                );
                // The age above is only worth redrawing about once a minute.
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(30));
            }
        }
        ui.add_space(4.0);
        let label = if matches!(state, State::Done(..)) { "Проверить снова" } else { "Проверить связь" };
        widgets::command(ui, widgets::REFRESH, label, false, !running).clicked()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_reach::Probe;
    use crate::route_check::Path;

    fn drawn(state: &State) -> Vec<String> {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let output = ctx.run_ui(Default::default(), |ui| {
            assert!(!draw(ui, state));
        });
        fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.job.text.clone()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, &mut out);
        }
        output.drop_without_applying_deltas();
        out
    }

    #[test]
    fn the_verdict_and_every_row_are_shown() {
        let report = Report {
            probes: vec![
                Probe {
                    name: "Gemini",
                    host: "gemini.google.com",
                    ip: Some("142.250.1.1".parse().unwrap()),
                    outcome: Outcome::Frozen { bytes: 16 * 1024 },
                    ms: 9000,
                },
                Probe {
                    name: "ChatGPT",
                    host: "chatgpt.com",
                    ip: Some("104.18.1.1".parse().unwrap()),
                    outcome: Outcome::Ok { status: 200, bytes: 131_072, volume: true },
                    ms: 700,
                },
            ],
            vpn_default: true,
            paths: vec![Some(Path::Tunnel("utun3".into())); 2],
        };
        let labels = drawn(&State::Done(report, Instant::now()));
        let has = |t: &str| labels.iter().any(|s| s.contains(t));
        assert!(has("Зависает: Gemini"));
        assert!(has("Gemini: зависло после 16 КБ, через туннель utun3"));
        assert!(has("ChatGPT: доступен, получено 128 КБ"));
        assert!(has("Проверить снова"));
        assert!(drawn(&State::Idle).iter().any(|s| s.contains("Проверить связь")));
    }
}

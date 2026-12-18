//! «Домены нейросетей для VPN»: the lists `--export-domains` prints, and what is
//! known about VPN protocols in Russian networks.

use std::time::{Duration, Instant};

use eframe::egui;

use crate::ai_domains::{self, Format};
use crate::gui::{theme, widgets};

const SHOW_FOR: Duration = Duration::from_secs(6);

#[derive(Default)]
pub(super) struct State {
    /// The last export: when, and what to say about it.
    note: Option<(Instant, Result<String, String>)>,
    login: bool,
    advice_open: bool,
}

fn button(format: Format) -> (&'static str, &'static str) {
    match format {
        Format::Xray => (widgets::COPY, "Скопировать для Xray"),
        Format::SingBox => (widgets::FOLDER, "Файл для sing-box"),
        Format::Amnezia => (widgets::FOLDER, "Файл для AmneziaVPN"),
    }
}

/// The export itself, with the line that reports it.
fn run(format: Format, login: bool) -> Result<String, String> {
    let text = ai_domains::export(format, login);
    let Some(name) = format.file_name() else {
        return if crate::utils::set_clipboard_text(&text) {
            Ok("Скопировано: вставьте в routing.rules".into())
        } else {
            Err("Не удалось скопировать".into())
        };
    };
    ai_domains::save_in(&crate::update::downloads_dir(), name, &text)
        .map(|p| format!("В «Загрузках»: {}", p.file_name().unwrap_or_default().to_string_lossy()))
        .map_err(|e| format!("Не удалось сохранить: {e}"))
}

pub(super) fn domains_card(ui: &mut egui::Ui, state: &mut State) {
    if let Some(format) = draw(ui, state) {
        state.note = Some((Instant::now(), run(format, state.login)));
    }
    advice_window(ui.ctx(), state);
}

/// Draws the card and returns the format whose button was pressed.
fn draw(ui: &mut egui::Ui, state: &mut State) -> Option<Format> {
    let colors = theme::palette(ui);
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        // The confirmation shares the title's row: below the buttons it would grow
        // the card past the window's bottom edge, where the page ends.
        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new("Домены нейросетей для VPN")
                    .size(13.0)
                    .color(colors.muted),
            );
            let Some((at, result)) = &state.note else { return };
            let left = SHOW_FOR.saturating_sub(at.elapsed());
            if left.is_zero() {
                return;
            }
            let (text, color) = match result {
                Ok(text) => (text, colors.ok),
                Err(text) => (text, colors.bad),
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(egui::RichText::new(text).size(12.0).color(color)).truncate(),
                );
            });
            ui.ctx().request_repaint_after(left);
        });
        widgets::hint(
            ui,
            "Список для вашего VPN-клиента: через VPN идёт только трафик к нейросетям. \
             Анлокер ничего не меняет в сети.",
        );
        ui.add_space(4.0);
        let mut pressed = None;
        ui.horizontal_wrapped(|ui| {
            for format in Format::ALL {
                let (icon, label) = button(format);
                if widgets::command(ui, icon, label, false, true).clicked() {
                    pressed = Some(format);
                }
            }
        });
        ui.add_space(4.0);
        widgets::switch_row(ui, &mut state.login, true, "Вход в аккаунты через VPN", |ui| {
            ui.label("Вход в аккаунты тоже через VPN");
            widgets::hint(
                ui,
                "Добавляет адреса входа Google и проверку Cloudflare. Через них идёт и вход \
                 в другие сервисы.",
            );
        });
        ui.add_space(4.0);
        if widgets::ghost(ui, "Если VPN не работает: советы для России").clicked() {
            state.advice_open = true;
        }
        pressed
    })
}

fn advice_window(ctx: &egui::Context, state: &mut State) {
    if !state.advice_open {
        return;
    }
    let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    egui::Window::new("VPN в российских сетях")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.set_width(520.0);
            widgets::hint(
                ui,
                &format!(
                    "Данные на {}. Блокировки меняются и зависят от оператора: \
                     проверяйте в своей сети.",
                    ai_domains::ADVICE_AS_OF
                ),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(230.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                for (title, text) in ai_domains::ADVICE {
                    ui.label(egui::RichText::new(*title).strong());
                    ui.label(egui::RichText::new(*text).size(13.0));
                    ui.add_space(8.0);
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                close |= widgets::primary(ui, "Понятно", true).clicked();
                ui.hyperlink_to("Источник: разбор te-st.org", ai_domains::ADVICE_SOURCE);
            });
        });
    if close {
        state.advice_open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(state: &mut State) -> Vec<String> {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        fn texts(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => out.push(t.galley.job.text.clone()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        // A window is laid out invisibly on its first frame.
        for _ in 0..3 {
            out.clear();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(crate::gui::WIN_W, 900.0),
                )),
                ..Default::default()
            };
            let output = ctx.run_ui(input, |ui| {
                assert_eq!(draw(ui, state), None);
                advice_window(ui.ctx(), state);
            });
            for clipped in &output.shapes {
                texts(&clipped.shape, &mut out);
            }
            output.drop_without_applying_deltas();
        }
        out
    }

    fn has(labels: &[String], text: &str) -> bool {
        labels.iter().any(|s| s.contains(text))
    }

    #[test]
    fn every_format_is_offered_and_the_result_is_shown() {
        let labels = drawn(&mut State::default());
        for format in Format::ALL {
            assert!(has(&labels, button(format).1));
        }
        assert!(has(&labels, "советы для России"));
        assert!(!has(&labels, "Данные на"));
        let note = |r| State { note: Some((Instant::now(), r)), ..Default::default() };
        assert!(has(&drawn(&mut note(Ok("В «Загрузках»: a.json".into()))), "a.json"));
        assert!(has(&drawn(&mut note(Err("Не удалось скопировать".into()))), "Не удалось"));
    }

    #[test]
    fn the_advice_is_dated_and_closed_with_a_button() {
        let labels = drawn(&mut State { advice_open: true, ..Default::default() });
        assert!(has(&labels, ai_domains::ADVICE_AS_OF));
        assert!(has(&labels, ai_domains::ADVICE[0].0));
        assert!(has(&labels, "Понятно"));
    }
}

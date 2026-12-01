//! «Доступ к Google»: what Antigravity's own log says (model answers, region
//! refusals and the API's words), and the route check of this machine
//! (`route_check`). The log is the first-hand signal: a router can send
//! Antigravity's and Gemini's domains through another exit than the rest of
//! the internet, and the route check only sees the general exit.

use std::time::Duration;

use eframe::egui;

use crate::gui::{theme, widgets, App, RouteCheck};
use crate::route_check::{Evidence, Report};
use crate::tui::status::{ago_text, plural};

/// What the card draws, read off the app so the drawing can be tested alone.
pub(super) struct Access<'a> {
    /// The newest region refusal in the client's log, how long ago, and how
    /// many fell in the last ten minutes.
    pub refusal: Option<(Duration, usize)>,
    /// A model answer was logged after that refusal.
    pub answered_after: bool,
    /// How long ago the model last answered, within the log's 12 hours.
    pub answered: Option<Duration>,
    /// The API's own words in the newest refusal, when the log line had them.
    pub answer: Option<String>,
    /// The country Google named in a recent refusal ("Detected location").
    pub detected: Option<String>,
    pub running: bool,
    /// The last check and how long ago it finished.
    pub done: Option<(&'a Report, Duration)>,
}

/// How long before a check a refusal still counts as one from the address
/// the check measured. A refusal starts a check by itself, so a current one
/// is seconds older than its check; an older one may predate a server switch.
const REFUSAL_BEFORE_CHECK: Duration = Duration::from_secs(2 * 60);

/// How long before a check a model answer still says the route works now.
const ANSWER_BEFORE_CHECK: Duration = Duration::from_secs(60 * 60);

/// The hosts the Gemini app and site talk to, for the note under the check.
const GEMINI_NOTE: &str = "Gemini (приложение и сайт) анлокер проверить не может: ответы своего API он в лог \
    не пишет. Если Gemini сообщает, что недоступен в вашей стране, его домены \
    robinfrontend-pa.googleapis.com и gemini.google.com должны идти тем же путём, что и домены Antigravity.";

impl Access<'_> {
    /// An unanswered refusal from about when the last check measured the exit.
    pub fn refused_at_check(&self) -> bool {
        match (self.refusal, self.done) {
            (Some((refused, _)), Some((_, checked))) => {
                !self.answered_after && refused <= checked + REFUSAL_BEFORE_CHECK
            }
            _ => false,
        }
    }

    /// What the log says about the time of the last check.
    pub fn evidence(&self) -> Evidence {
        let checked = self.done.map_or(Duration::ZERO, |(_, ago)| ago);
        let answered = self.answered.is_some_and(|ago| {
            ago <= checked + ANSWER_BEFORE_CHECK && (self.refusal.is_none() || self.answered_after)
        });
        let refused = self.refused_at_check();
        Evidence {
            refused,
            answered,
            detected: self.detected.clone().filter(|_| refused || !answered),
        }
    }
}

pub(super) fn access_of(app: &App) -> Access<'_> {
    let aged = app.gate_at.elapsed();
    let refusal = app.gate.refused_long.map(|r| {
        (
            r.ago + aged,
            app.gate.seen.map_or(0, |s| s.count),
        )
    });
    let answered_after = match (app.gate.refused_long, app.gate.answered) {
        (Some(r), Some(a)) => a.ago < r.ago,
        _ => false,
    };
    let (running, done) = match &app.route {
        RouteCheck::Idle => (false, None),
        RouteCheck::Running(_) => (true, None),
        RouteCheck::Done { report, at } => (false, Some((report, at.elapsed()))),
    };
    Access {
        refusal,
        answered_after,
        answered: app.gate.answered.map(|a| a.ago + aged),
        answer: app.gate.refusal_answers.first().map(|(_, r)| r.text()),
        detected: app
            .gate
            .refusal_answers
            .iter()
            .find_map(|(_, r)| r.detected.clone()),
        running,
        done,
    }
}

/// The log's evidence about the last check (`Access::evidence`).
pub(in crate::gui) fn evidence(app: &App) -> Evidence {
    access_of(app).evidence()
}

/// Draws the card. True when «Проверить маршрут к Google» was pressed.
pub(super) fn google_card(ui: &mut egui::Ui, a: &Access) -> bool {
    let colors = theme::palette(ui);
    widgets::card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(
            egui::RichText::new("Доступ к Google")
                .size(13.0)
                .color(colors.muted),
        );
        let refused_now = a.refusal.filter(|_| !a.answered_after);
        if let Some((ago, count)) = refused_now {
            ui.horizontal_wrapped(|ui| {
                widgets::dot(ui, colors.warn);
                ui.label(
                    egui::RichText::new(format!(
                        "API Google отказал Antigravity по региону — {}",
                        ago_text(ago)
                    ))
                    .size(14.0)
                    .color(colors.warn),
                );
            });
            let times = if count > 0 {
                format!(
                    ", {count} {} за 10 минут",
                    plural(count as u64, "раз", "раза", "раз")
                )
            } else {
                String::new()
            };
            let said = a.answer.clone().unwrap_or_else(|| {
                "«User location is not supported» или «location is not eligible»".into()
            });
            widgets::hint(ui, &format!("{said}{times}"));
            ui.add_space(4.0);
        } else if let Some(answered) = a.answered {
            ui.horizontal_wrapped(|ui| {
                widgets::dot(ui, colors.ok);
                ui.label(
                    egui::RichText::new(format!(
                        "Antigravity: модель отвечала {}",
                        ago_text(answered)
                    ))
                    .size(14.0),
                );
            });
            if let Some((ago, _)) = a.refusal {
                widgets::hint(
                    ui,
                    &format!(
                        "Последний отказ по региону — {}. Если отказы повторяются, VPN ненадолго \
                         отключается или переподключается, и запросы в это время уходят напрямую.",
                        ago_text(ago)
                    ),
                );
            }
            ui.add_space(4.0);
        }

        if a.running {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(14.0));
                ui.label("Проверяем маршрут к Google…");
            });
        } else if let Some((report, ago)) = a.done {
            let advice = report.advice_for(&a.evidence());
            let color = if advice.ok { colors.ok } else { colors.warn };
            ui.horizontal_wrapped(|ui| {
                widgets::dot(ui, color);
                ui.label(
                    egui::RichText::new(&advice.title)
                        .size(14.0)
                        .strong()
                        .color(color),
                );
            });
            ui.label(egui::RichText::new(&advice.detail).size(13.5));
            for line in report.lines() {
                widgets::hint(ui, &line);
            }
            widgets::hint(ui, GEMINI_NOTE);
            widgets::hint(ui, &format!("Проверено {}", ago_text(ago)));
        } else if a.refusal.is_none() && a.answered.is_none() {
            widgets::hint(
                ui,
                "Покажет, через какой интерфейс и из какой страны этот компьютер выходит к Google \
                 по IPv4 и IPv6. Работает ли сам Antigravity, видно по его логу выше.",
            );
        }
        ui.add_space(3.0);
        ui.add_enabled_ui(!a.running, |ui| {
            widgets::ghost(ui, "Проверить маршрут к Google").clicked()
        })
        .inner
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route_check::{Family, Path, Side};

    fn drawn(a: &Access) -> Vec<String> {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let output = ctx.run_ui(Default::default(), |ui| {
            egui::CentralPanel::default().show(ui, |ui| google_card(ui, a));
        });
        let labels = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        output.drop_without_applying_deltas();
        labels
    }

    fn fine_report() -> Report {
        Report {
            vpn_default: false,
            v4: Side {
                family: Family::V4,
                path: Path::Direct("en0".into()),
                exit: Some("KZ".into()),
                exit_elsewhere: false,
            },
            v6: Side {
                family: Family::V6,
                path: Path::NoRoute,
                exit: None,
                exit_elsewhere: false,
            },
            live: vec![],
        }
    }

    #[test]
    fn a_fresh_refusal_is_shown_with_its_count() {
        let labels = drawn(&Access {
            refusal: Some((Duration::from_secs(5 * 60), 2)),
            answered_after: false,
            answered: None,
            answer: None,
            detected: None,
            running: true,
            done: None,
        });
        for want in [
            "Доступ к Google",
            "API Google отказал Antigravity по региону — 5 минут назад",
            "«User location is not supported» или «location is not eligible», 2 раза за 10 минут",
            "Проверяем маршрут к Google…",
            "Проверить маршрут к Google",
        ] {
            assert!(labels.iter().any(|s| s == want), "{want} not in {labels:?}");
        }
    }

    #[test]
    fn a_clean_route_under_a_live_refusal_blames_the_address() {
        let report = fine_report();
        let labels = drawn(&Access {
            refusal: Some((Duration::from_secs(60), 1)),
            answered_after: false,
            answered: None,
            answer: None,
            detected: None,
            running: false,
            done: Some((&report, Duration::from_secs(5))),
        });
        assert!(labels.iter().any(|s| s == "API Google отдаёт ошибку на ваш адрес"));
        assert!(!labels.iter().any(|s| s == "Маршрут к Google в порядке"));
        assert!(labels.iter().any(|s| s == "IPv4: напрямую через en0, выход в интернет (Cloudflare) — Казахстан (KZ)"));
        assert!(labels.iter().any(|s| s == "Проверено только что"));
    }

    #[test]
    fn a_refusal_from_before_a_server_switch_is_not_pinned_on_the_new_exit() {
        // Refused 20 minutes ago, checked a minute ago after switching to the UK.
        let mut report = fine_report();
        report.v4.exit = Some("GB".into());
        let labels = drawn(&Access {
            refusal: Some((Duration::from_secs(20 * 60), 0)),
            answered_after: false,
            answered: None,
            answer: None,
            detected: None,
            running: false,
            done: Some((&report, Duration::from_secs(60))),
        });
        assert!(labels.iter().any(|s| s == "Маршрут к Google в порядке"));
        assert!(!labels.iter().any(|s| s == "API Google отдаёт ошибку на ваш адрес"));
    }

    #[test]
    fn a_refusal_followed_by_an_answer_reads_as_working() {
        // The owner's network, 2026-12-01: Cloudflare sees KZ, Antigravity
        // answers through the router's NL tunnel.
        let report = fine_report();
        let labels = drawn(&Access {
            refusal: Some((Duration::from_secs(40 * 60), 0)),
            answered_after: true,
            answered: Some(Duration::from_secs(4 * 60)),
            answer: None,
            detected: None,
            running: false,
            done: Some((&report, Duration::from_secs(5))),
        });
        for want in [
            "Antigravity: модель отвечала 4 минуты назад",
            "Antigravity работает",
            "IPv4: напрямую через en0, выход в интернет (Cloudflare) — Казахстан (KZ)",
            GEMINI_NOTE,
        ] {
            assert!(labels.iter().any(|s| s == want), "{want} not in {labels:?}");
        }
        assert!(labels.iter().any(|s| s.starts_with("Последний отказ по региону — 40 минут назад.")));
        assert!(!labels.iter().any(|s| s == "API Google отдаёт ошибку на ваш адрес"));
    }

    #[test]
    fn google_s_own_region_is_named_under_a_refusal() {
        let report = fine_report();
        let a = Access {
            refusal: Some((Duration::from_secs(30), 4)),
            answered_after: false,
            answered: Some(Duration::from_secs(3 * 3600)),
            answer: None,
            detected: Some("RU".into()),
            running: false,
            done: Some((&report, Duration::from_secs(10))),
        };
        let ev = a.evidence();
        assert!(ev.refused && !ev.answered);
        assert_eq!(ev.detected.as_deref(), Some("RU"));
        let labels = drawn(&a);
        assert!(labels.iter().any(|s| s == "API Google отдаёт ошибку на ваш адрес"));
        assert!(labels.iter().any(|s| s.contains("Google сам определил регион: Россия (RU)")));
    }

    #[test]
    fn the_apis_own_words_replace_the_generic_hint() {
        let labels = drawn(&Access {
            refusal: Some((Duration::from_secs(30), 3)),
            answered_after: false,
            answered: None,
            detected: None,
            answer: Some(
                "Запрос модели: 400 FAILED_PRECONDITION — «User location is not supported for the API use»"
                    .into(),
            ),
            running: true,
            done: None,
        });
        assert!(labels.iter().any(|s| s
            == "Запрос модели: 400 FAILED_PRECONDITION — «User location is not supported for the API use», \
3 раза за 10 минут"));
    }
}

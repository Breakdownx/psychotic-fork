//! Formats the terminal diagnostic report, with paths masked.

use std::fmt::Write as _;

use crate::gate::View;
use crate::ops::{State, Status};
use crate::utils::mask_path;

/// The report exists in development builds only (owner, 2026-11-03: «создавать
/// отчёты больше не надо»). Release builds show no button, no TUI row and no
/// `o` key, and no message sends a user to «Сохранить отчёт».
pub const ENABLED: bool = cfg!(debug_assertions);

/// The tail of a «what to try» message: the report when it can be made.
pub fn when_stuck() -> &'static str {
    if ENABLED {
        " Не помогло — нажмите «Сохранить отчёт»."
    } else {
        ""
    }
}

pub fn build(status: Option<&Status>, view: &View) -> String {
    let mut out = String::new();
    let now = crate::utils::local_clock().map_or_else(String::new, |c| c.hms());
    let _ = writeln!(
        out,
        "{} — отчёт {}",
        crate::update::app_title(),
        now
    );

    match status {
        Some(s) => status_part(&mut out, s),
        None => {
            let _ = writeln!(out, "Состояние системы ещё не прочитано.");
        }
    }

    let _ = writeln!(out, "\n— Antigravity (его собственные логи)");
    match view.answered {
        Some(a) => {
            let _ = writeln!(
                out,
                "Последний ответ модели: {} (за 12 ч: {})",
                super::status::ago_text(a.ago),
                a.count
            );
        }
        None => {
            let _ = writeln!(out, "Ответов модели за 12 ч в логах нет.");
        }
    }
    match view.refused_long {
        Some(r) => {
            let _ = writeln!(
                out,
                "Последняя ошибка 400: {} (строк за 10 мин: {})",
                super::status::ago_text(r.ago),
                view.seen.map_or(0, |s| s.count)
            );
        }
        None => {
            let _ = writeln!(out, "Ошибок 400 за 12 ч в логах нет.");
        }
    }
    if let Some(o) = &view.overloaded {
        let model = if o.model.is_empty() {
            String::new()
        } else {
            format!(", модель {}", o.model)
        };
        let _ = writeln!(
            out,
            "Ошибка 503 (нет мощностей у Google{model}): {}, строк за 10 мин: {}",
            super::status::ago_text(o.ago),
            o.count
        );
    }
    if let Some(e) = &view.server_errors {
        let _ = writeln!(
            out,
            "Ошибки на стороне Google (503/429/500) за 12 ч: {}, последняя {}",
            e.count,
            super::status::ago_text(e.ago)
        );
    }
    if let Some(u) = &view.unauthorized {
        let _ = writeln!(
            out,
            "Ошибка 401 (учётные данные не приняты): {}, строк за 10 мин: {}",
            super::status::ago_text(u.ago),
            u.count
        );
    }
    // When, and on which host - never the link: it carries a one-time token,
    // and the report is made to be sent to someone else.
    if let Some(v) = &view.verify {
        let host = v
            .url
            .strip_prefix("https://")
            .and_then(|r| r.split(['/', '?', '#']).next())
            .unwrap_or("");
        let _ = writeln!(
            out,
            "Google просил верификацию аккаунта: {} ({host})",
            super::status::ago_text(v.ago)
        );
    }
    out
}

fn onoff(s: &State) -> String {
    match s {
        State::On => "вкл".to_string(),
        State::Off => "выкл".to_string(),
        State::Partial(n) => format!("частично ({n})"),
        State::OffNote(n) => format!("выкл ({n})"),
        State::Blocked(n) => format!("недоступно ({n})"),
    }
}

fn status_part(out: &mut String, s: &Status) {
    let _ = writeln!(
        out,
        "Права администратора: {}",
        if s.admin { "да" } else { "нет" }
    );
    let _ = writeln!(out, "\n— Установки");
    for row in &s.installs {
        let path = row
            .path
            .as_ref()
            .map(|p| mask_path(&p.display().to_string()))
            .unwrap_or_else(|| "не найдена".to_string());
        let patched = match row.patched {
            Some(true) => "пропатчена",
            Some(false) => "НЕ пропатчена",
            None => "не проверена",
        };
        let _ = writeln!(out, "{}: {} — {}", row.label, path, patched);
    }
    let _ = writeln!(out, "\n— Переключатели");
    let _ = writeln!(out, "Разблокировка входа: {}", onoff(&s.client_patch));
    let _ = writeln!(out, "Автопатч: {}", onoff(&s.watchdog));
}

#[cfg(test)]
mod tests {
    /// What «Сохранить отчёт» writes to the file on this machine, minus the
    /// system scan the window adds. Reads, never asserts content.
    ///
    ///     cargo test prints_the_report -- --ignored --nocapture
    #[test]
    #[ignore = "prints a report of this machine; run with --ignored"]
    fn prints_the_report() {
        let text = super::build(None, &crate::gate::View::default());
        println!("{text}");
        assert!(text.contains("отчёт"));
    }
}

//! Builds the terminal status card from the latest status and watcher snapshots.
//!
//! The rules that shaped it, each one a bug that shipped before:
//!
//! * **"Работает" needs proof.** Only a model answer in the client's own log
//!   turns the card green. Silence after a refusal used to read as "fixed" -
//!   and silence is also exactly what a user who gave up produces (G50).
//! * **One action at most, and a real one.** A card that says what is wrong
//!   carries the button that fixes it, or says plainly that there is nothing
//!   to press.

use std::time::Duration;

use crate::gate::View;
use crate::ops::{Cap, Status};

/// How the card is coloured, and how loud it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Proven working.
    Ok,
    /// Set up, nothing proven yet: waiting for the user's next message.
    Wait,
    /// Something only the user can do.
    Action,
    /// Switched off, or nothing to work on.
    Off,
}

/// The one button a card may carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Turn everything on.
    EnableAll,
    /// Restart this program elevated.
    Elevate,
    /// Open Google's verification page (`Facts::verify`) in the browser.
    Verify,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::EnableAll => "Включить всё",
            Action::Elevate => "Перезапустить от имени администратора",
            Action::Verify => "Пройти верификацию в браузере",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Headline {
    pub tone: Tone,
    pub title: String,
    pub detail: String,
    pub action: Option<Action>,
}

/// Everything the verdict is made of. Plain values, so a test can build any
/// state the window can be in.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Windows and elevated (or not Windows, where nothing needs it).
    pub admin: bool,
    /// At least one Antigravity install was found.
    pub installs_found: bool,
    /// The account patch is on everywhere it can be.
    pub patch_on: bool,
    /// Auto-patch is on.
    pub watchdog_on: bool,
    /// The newest refusal in a client log (over the same twelve hours as
    /// `answer`): how long ago, and how many lines in the last ten minutes.
    pub refusal: Option<(Duration, usize)>,
    /// The newest model answer in a client log, how long ago.
    pub answer: Option<Duration>,
    /// The newest time Google asked for the account to be verified: how long
    /// ago, and the page it gave. `headline` decides whether it still stands.
    pub verify: Option<(Duration, String)>,
    /// The newest 503 "no capacity" in the last ten minutes: how long ago, and
    /// the model it named (empty if none).
    pub overloaded: Option<(Duration, String)>,
    /// The newest 401 in the last ten minutes: how long ago, and how many.
    pub unauthorized: Option<(Duration, usize)>,
    /// macOS only: an install is unpatched and its `.app` bundle refuses the
    /// write (App Management). The card then says what to grant instead of
    /// offering a patch button that fails the same way. Always false elsewhere.
    pub patch_blocked: bool,
    /// macOS only: the patch is switched off, an install is still patched, and
    /// its `.app` refuses the write that would take the patch out.
    pub unpatch_blocked: bool,
}

/// One 401 can be a token refreshed a moment late; a credential Google stopped
/// accepting fails every call, hundreds of times (G11).
const UNAUTH_LINES: usize = 2;

/// How long a verification demand stays on the card with no answer after it.
/// The page carries a one-time token; past this the client has usually asked
/// again and logged a fresh one, and an old link is more likely to fail than
/// help.
const VERIFY_FOR: Duration = Duration::from_secs(30 * 60);

/// About three refused turns (each writes four lines) with no answer in
/// between: past that, "send it again" has been tried and did not help.
const STUCK_LINES: usize = 12;

/// How long a refusal is current enough to request immediate action.
const REFUSAL_RECENT: Duration = Duration::from_secs(10 * 60);

impl Facts {
    /// Read off a status snapshot and the gate watcher's last view, which is
    /// `gate_age` old: the watcher sends an age measured at its own tick and
    /// then stays quiet while nothing changes, so the front end ages its copy.
    pub fn read(s: &Status, gate: &View, gate_age: Duration) -> Facts {
        let aged = |ago: Duration| ago + gate_age;
        // Newest over twelve hours, so an old refusal still outranks an older
        // answer; counted over the last ten minutes, which is what "it keeps
        // happening" means.
        let refusal = gate
            .refused_long
            .map(|x| (aged(x.ago), gate.seen.map_or(0, |s| s.count)));
        let answer = gate.answered.map(|x| aged(x.ago));
        Facts {
            admin: s.admin || !cfg!(target_os = "windows"),
            installs_found: s.installs.iter().any(|r| r.path.is_some()),
            patch_on: s.client_patch.is_on(),
            watchdog_on: s.watchdog.is_on(),
            refusal,
            answer,
            verify: gate.verify.as_ref().map(|v| (aged(v.ago), v.url.clone())),
            overloaded: gate
                .overloaded
                .as_ref()
                .map(|o| (aged(o.ago), o.model.clone())),
            unauthorized: gate.unauthorized.map(|u| (aged(u.ago), u.count)),
            patch_blocked: s.patch_blocked,
            unpatch_blocked: s.unpatch_blocked,
        }
    }
}

/// Labels and descriptions for the switches in the terminal.
pub fn switch_text(cap: Cap) -> (&'static str, &'static str) {
    match cap {
        Cap::ClientPatch => (
            "Вход в аккаунт из-под санкций",
            "Снимает блокировку входа в Google-аккаунт из санкционного региона.",
        ),
        Cap::Watchdog => (
            "Автопатч",
            "Сам накладывает патч на найденный Antigravity — сразу после установки и после каждого обновления, которое его стирает.",
        ),
    }
}

pub fn headline(f: &Facts) -> Headline {
    // Nothing to work on. Said first: every other card assumes Antigravity is
    // installed, and a button that patches nothing is not an action.
    if !f.installs_found && !f.patch_on {
        return Headline {
            tone: Tone::Off,
            title: "Antigravity не найден".into(),
            detail: "Установите Antigravity или укажите папку с ним ниже — карандаш рядом с нужной строкой."
                .into(),
            action: None,
        };
    }

    // Google itself stopped the account until it is verified. Above everything
    // else: no switch changes this, only the user in a
    // browser - and the client does not always offer the button for it.
    // Only while nothing has answered since: an answer after it means the
    // account was verified, whatever the log still says.
    let verify_due = f
        .verify
        .as_ref()
        .filter(|(ago, _)| *ago <= VERIFY_FOR && f.answer.is_none_or(|a| a > *ago));
    if let Some((ago, _)) = verify_due {
        return Headline {
            tone: Tone::Action,
            title: "Нужна верификация аккаунта Google".into(),
            detail: format!(
                "Google попросил подтвердить аккаунт — {}. Antigravity не всегда показывает \
                 для этого кнопку. Нажмите кнопку ниже: страница Google откроется в браузере \
                 по умолчанию — в нём должен быть выполнен вход в этот же аккаунт. После \
                 подтверждения отправьте сообщение в Antigravity ещё раз.",
                ago_text(*ago)
            ),
            action: Some(Action::Verify),
        };
    }

    // Google errors the patch cannot fix and must not be blamed for: both mean
    // the request got past the gate. Only while nothing has answered since.
    let unanswered = |ago: Duration| f.answer.is_none_or(|a| a > ago);
    let unauthorized = f
        .unauthorized
        .filter(|(ago, n)| *ago <= crate::gate::RECENT && *n >= UNAUTH_LINES && unanswered(*ago));
    if let Some((ago, _)) = unauthorized {
        return Headline {
            tone: Tone::Action,
            title: "Antigravity нужно перезайти в аккаунт".into(),
            detail: format!(
                "Google отвечает ошибкой 401 — {}: учётные данные Antigravity перестали \
                 совпадать. Выйдите из аккаунта в Antigravity и войдите заново. Анлокер эту \
                 ошибку не исправит.",
                ago_text(ago)
            ),
            action: None,
        };
    }
    // A refusal newer than the 503 is the news; the 503 was an earlier turn.
    let overloaded = f.overloaded.as_ref().filter(|(ago, _)| {
        *ago <= crate::gate::RECENT && unanswered(*ago) && f.refusal.is_none_or(|(r, _)| r > *ago)
    });
    if let Some((ago, model)) = overloaded {
        let which = if model.is_empty() {
            String::new()
        } else {
            format!(" для модели «{model}»")
        };
        return Headline {
            tone: Tone::Action,
            title: "Серверы Google перегружены".into(),
            detail: format!(
                "Google отвечает ошибкой 503 — {}: нет свободных мощностей{which}. Анлокер тут ни \
                 при чём — запрос до Google дошёл. Рекомендуется выбрать в Antigravity другую \
                 модель или повторить позже.",
                ago_text(*ago)
            ),
            action: None,
        };
    }

    // macOS put the install behind App Management and the write is refused: the
    // one reason "Включить всё" keeps leaving the client unpatched. Said with the
    // step that actually fixes it, above the generic "включено не всё" so the
    // button is not a loop. The button stays so a retry after granting is one
    // click away.
    // The same refusal the other way: the patch was switched off or deactivated
    // and macOS will not let it come out, so the switch snaps back to on.
    if f.unpatch_blocked {
        #[cfg(target_os = "macos")]
        let who = crate::macos::app_management_grantee();
        #[cfg(not(target_os = "macos"))]
        let who = "программу, из которой запущен анлокер";
        return Headline {
            tone: Tone::Action,
            title: "macOS не даёт снять патч".into(),
            detail: format!(
                "Antigravity стоит в защищённой папке, и macOS не даёт анлокеру вернуть его \
                 файлы. Откройте «Системные настройки» → «Конфиденциальность и безопасность» → \
                 «Управление приложениями» и включите там {who}, затем снова выключите \
                 «Разблокировку входа» или повторите «Полную деактивацию»."
            ),
            action: None,
        };
    }

    if f.patch_blocked {
        #[cfg(target_os = "macos")]
        let who = crate::macos::app_management_grantee();
        #[cfg(not(target_os = "macos"))]
        let who = "программу, из которой запущен анлокер";
        return Headline {
            tone: Tone::Action,
            title: "macOS не даёт пропатчить Antigravity".into(),
            detail: format!(
                "Antigravity стоит в защищённой папке, и macOS не даёт анлокеру изменить его \
                 файлы. Откройте «Системные настройки» → «Конфиденциальность и безопасность» → \
                 «Управление приложениями» и включите там {who}, затем нажмите «Включить всё»."
            ),
            action: Some(Action::EnableAll),
        };
    }

    if !f.patch_on {
        return Headline {
            tone: Tone::Off,
            title: "Включено не всё".into(),
            detail: "Разблокировка входа выключена. Antigravity закроется на пару секунд.".into(),
            action: Some(Action::EnableAll),
        };
    }

    // Auto-patch on Windows is a machine task: without an administrator the
    // patch works, but an update of Antigravity will wipe it unnoticed.
    if !f.admin && !f.watchdog_on {
        return Headline {
            tone: Tone::Action,
            title: "Нужны права администратора".into(),
            detail: "Без них не включить автопатч, и обновление Antigravity сотрёт патч. \
                     Разблокировка входа работает и так."
                .into(),
            action: Some(Action::Elevate),
        };
    }

    // A refusal newer than the newest answer is the live problem.
    let refused_last = match (f.refusal, f.answer) {
        (Some((r, _)), Some(a)) => r < a,
        (Some(_), None) => true,
        _ => false,
    };
    if refused_last {
        let (ago, lines) = f.refusal.unwrap_or_default();
        if ago > REFUSAL_RECENT {
            return Headline {
                tone: Tone::Wait,
                title: "Нужна проверка".into(),
                detail: format!(
                    "Последний раз была ошибка 400 — {}, и после неё модель не отвечала. \
                     Отправьте сообщение в Antigravity ещё раз; если ошибка повторится, \
                     проверьте настройки VPN.",
                    ago_text(ago)
                ),
                action: None,
            };
        }
        if lines >= STUCK_LINES {
            return Headline {
                tone: Tone::Action,
                title: "Ошибка 400 повторяется".into(),
                detail: format!(
                    "Последняя — {}. Проверьте, что Antigravity идёт через VPN \
                     с выходом в разрешённой стране, и отправьте сообщение ещё раз.{}",
                    ago_text(ago),
                    super::report::when_stuck()
                ),
                action: None,
            };
        }
        return Headline {
            tone: Tone::Action,
            title: "Ошибка 400 в Antigravity".into(),
            detail: format!("Google отклонил запрос {}. Проверьте подключение Antigravity и настройки VPN. Отправьте сообщение ещё раз.", ago_text(ago)),
            action: None,
        };
    }

    if let Some(ago) = f.answer {
        return Headline {
            tone: Tone::Ok,
            title: "Работает".into(),
            detail: format!("Модель ответила {}.", ago_text(ago)),
            action: None,
        };
    }

    Headline {
        tone: Tone::Wait,
        title: "Патч входа включён".into(),
        detail: "Напишите что-нибудь в чат Antigravity — здесь появится подтверждение, что модель \
                 ответила."
            .into(),
        action: None,
    }
}

/// «только что», «22 секунды назад», «3 минуты назад», «2 часа назад».
pub fn ago_text(d: Duration) -> String {
    let secs = d.as_secs();
    if secs < 15 {
        return "только что".to_string();
    }
    if secs < 60 {
        return format!(
            "{} {} назад",
            secs,
            plural(secs, "секунду", "секунды", "секунд")
        );
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!(
            "{} {} назад",
            mins,
            plural(mins, "минуту", "минуты", "минут")
        );
    }
    let hours = mins / 60;
    format!("{} {} назад", hours, plural(hours, "час", "часа", "часов"))
}

/// Russian counts in three forms.
pub fn plural(n: u64, one: &'static str, few: &'static str, many: &'static str) -> &'static str {
    if n % 100 / 10 == 1 {
        return many;
    }
    match n % 10 {
        1 => one,
        2..=4 => few,
        _ => many,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working() -> Facts {
        Facts {
            admin: true,
            installs_found: true,
            patch_on: true,
            watchdog_on: true,
            ..Facts::default()
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// macOS App Management refusing the write must not read as a plain "включено
    /// не всё": the card has to name the grant, or the patch button just loops.
    #[test]
    fn an_app_management_block_names_the_fix() {
        let f = Facts {
            patch_blocked: true,
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Action);
        assert!(
            h.detail.contains("Управление приложениями"),
            "{}",
            h.detail
        );
        assert_eq!(h.action, Some(Action::EnableAll));
    }

    /// The other direction (field report, 2026-11-25): switched off, still
    /// patched, the write refused. The card names the grant and says to switch
    /// off again - never "Включить всё", which would undo what was asked.
    #[test]
    fn a_refused_unpatch_names_the_fix_and_offers_no_enable() {
        let f = Facts {
            unpatch_blocked: true,
            patch_blocked: true,
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Action);
        assert!(h.title.contains("снять патч"), "{}", h.title);
        assert!(h.detail.contains("Управление приложениями"), "{}", h.detail);
        assert_eq!(h.action, None);
    }

    /// G50, the report that started this: a refusal, then quiet. Quiet is not
    /// proof - the card must not turn green without a model answer after it.
    #[test]
    fn silence_after_a_refusal_is_not_working() {
        let f = Facts {
            refusal: Some((secs(300), 4)),
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Action);
        assert!(
            h.detail.contains("Отправьте сообщение ещё раз"),
            "{}",
            h.detail
        );
    }

    #[test]
    fn an_answer_after_the_refusal_is_working() {
        let f = Facts {
            refusal: Some((secs(300), 4)),
            answer: Some(secs(60)),
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Ok);
        assert_eq!(h.title, "Работает");
        assert!(h.detail.contains("1 минуту назад"), "{}", h.detail);
    }

    /// Found live: an answer, then a refusal, then quiet. Once the refusal is
    /// older than the fixing window the card must not fall back to the answer
    /// before it and say «Работает».
    #[test]
    fn an_old_refusal_after_the_last_answer_asks_for_a_check_not_a_green_card() {
        let f = Facts {
            refusal: Some((secs(13 * 60), 0)),
            answer: Some(secs(14 * 60)),
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Wait);
        assert_eq!(h.title, "Нужна проверка");
        // And an answer after that same refusal is working again.
        let f = Facts {
            refusal: Some((secs(13 * 60), 0)),
            answer: Some(secs(60)),
            ..working()
        };
        assert_eq!(headline(&f).tone, Tone::Ok);
    }

    #[test]
    fn a_refusal_after_the_last_answer_is_the_live_problem() {
        let f = Facts {
            refusal: Some((secs(20), 4)),
            answer: Some(secs(600)),
            ..working()
        };
        assert_eq!(headline(&f).tone, Tone::Action);
    }

    #[test]
    fn set_up_and_unproven_asks_for_a_message_and_claims_nothing() {
        let h = headline(&working());
        assert_eq!(h.tone, Tone::Wait);
        assert!(!h.detail.contains("работает"), "{}", h.detail);
        assert_eq!(h.action, None);
    }

    #[test]
    fn many_refusals_with_no_answer_stop_promising_and_say_what_to_try() {
        let f = Facts {
            refusal: Some((secs(10), STUCK_LINES)),
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Action);
        assert_eq!(
            h.detail.contains("Сохранить отчёт"),
            super::super::report::ENABLED,
            "{}",
            h.detail
        );
    }

    #[test]
    fn switched_off_offers_the_one_button_and_warns_when_it_closes_antigravity() {
        let f = Facts {
            patch_on: false,
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.action, Some(Action::EnableAll));
        assert!(h.detail.contains("закроется"), "{}", h.detail);
    }

    #[test]
    fn without_admin_the_button_is_elevation_but_only_when_there_is_work_for_it() {
        let f = Facts {
            admin: false,
            watchdog_on: false,
            ..working()
        };
        assert_eq!(headline(&f).action, Some(Action::Elevate));
        // Everything is on: an unelevated window has nothing to ask for.
        let f = Facts {
            admin: false,
            answer: Some(secs(30)),
            ..working()
        };
        assert_eq!(headline(&f).tone, Tone::Ok);
    }

    #[test]
    fn nothing_installed_is_said_without_a_button() {
        let f = Facts {
            installs_found: false,
            patch_on: false,
            ..working()
        };
        let h = headline(&f);
        assert_eq!(h.tone, Tone::Off);
        assert_eq!(h.action, None);
    }

    #[test]
    fn russian_counts_in_three_forms() {
        let minutes = |n| plural(n, "минуту", "минуты", "минут");
        assert_eq!(minutes(1), "минуту");
        assert_eq!(minutes(2), "минуты");
        assert_eq!(minutes(5), "минут");
        assert_eq!(minutes(11), "минут");
        assert_eq!(minutes(21), "минуту");
        assert_eq!(minutes(22), "минуты");
        assert_eq!(minutes(0), "минут");
    }

    #[test]
    fn an_age_reads_as_a_person_would_say_it() {
        assert_eq!(ago_text(secs(3)), "только что");
        assert_eq!(ago_text(secs(22)), "22 секунды назад");
        assert_eq!(ago_text(secs(61)), "1 минуту назад");
        assert_eq!(ago_text(secs(9 * 60)), "9 минут назад");
        assert_eq!(ago_text(secs(2 * 3600 + 5)), "2 часа назад");
        assert_eq!(ago_text(secs(5 * 3600)), "5 часов назад");
    }

    #[test]
    fn set_up_and_unproven_says_the_patch_is_on_and_offers_nothing() {
        let h = headline(&working());
        assert_eq!(h.title, "Патч входа включён");
        assert_eq!(h.action, None);
        let refused = headline(&Facts { refusal: Some((secs(5), 4)), ..working() });
        assert_eq!(refused.title, "Ошибка 400 в Antigravity");
        assert_eq!(refused.action, None);
    }

    /// Google stopped the account: the card says so above everything, red, with
    /// the one button that helps - even with the patch switched off, which has
    /// nothing to do with it.
    #[test]
    fn a_verification_demand_tops_the_card_until_an_answer_follows() {
        let url = "https://accounts.google.com/signin/continue?a=1&b=2".to_string();
        let asked = Facts {
            verify: Some((secs(120), url.clone())),
            answer: Some(secs(900)),
            patch_on: false,
            ..working()
        };
        let h = headline(&asked);
        assert_eq!(h.tone, Tone::Action);
        assert_eq!(h.action, Some(Action::Verify));

        let answered_since = Facts {
            verify: Some((secs(120), url.clone())),
            answer: Some(secs(30)),
            ..working()
        };
        assert_ne!(headline(&answered_since).action, Some(Action::Verify));

        let stale = Facts {
            verify: Some((VERIFY_FOR + secs(1), url)),
            ..working()
        };
        assert_ne!(headline(&stale).action, Some(Action::Verify));
    }

    /// A 503 is Google out of capacity, not the patch: the card says to pick
    /// another model, and lets go once a model answers or a 400 comes after it.
    #[test]
    fn a_503_asks_for_another_model_until_an_answer_follows() {
        let busy = Facts {
            overloaded: Some((secs(60), "gemini-3.8-flash-high".into())),
            answer: Some(secs(900)),
            ..working()
        };
        let h = headline(&busy);
        assert_eq!(h.title, "Серверы Google перегружены");
        assert!(h.detail.contains("gemini-3.8-flash-high"), "{}", h.detail);
        assert!(h.detail.contains("другую"), "{}", h.detail);

        let answered = Facts {
            overloaded: Some((secs(60), String::new())),
            answer: Some(secs(10)),
            ..working()
        };
        assert_ne!(headline(&answered).title, "Серверы Google перегружены");

        let refused_after = Facts {
            overloaded: Some((secs(300), String::new())),
            refusal: Some((secs(30), 4)),
            ..working()
        };
        assert_ne!(headline(&refused_after).title, "Серверы Google перегружены");
    }

    /// A 401 that keeps coming is a credential Google no longer accepts: the
    /// card asks for a re-login; a single one is a token refreshed late.
    #[test]
    fn repeated_401_asks_to_sign_in_again() {
        let bad = Facts {
            unauthorized: Some((secs(30), 12)),
            ..working()
        };
        let h = headline(&bad);
        assert_eq!(h.title, "Antigravity нужно перезайти в аккаунт");
        assert!(h.detail.contains("Выйдите"), "{}", h.detail);

        let once = Facts {
            unauthorized: Some((secs(30), 1)),
            ..working()
        };
        assert_ne!(headline(&once).title, h.title);

        let answered = Facts {
            unauthorized: Some((secs(30), 12)),
            answer: Some(secs(5)),
            ..working()
        };
        assert_ne!(headline(&answered).title, h.title);
    }
}
